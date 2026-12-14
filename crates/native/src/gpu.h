// Prefer two queues. A shared queue requires Vulkan's internal synchronization.
// The host retains its VkInstance until the last device/texture reference dies.
#include <libavutil/hwcontext_vulkan.h>
#include <pthread.h>
#include <libplacebo/vulkan.h>
#include <libplacebo/renderer.h>
#include <libplacebo/utils/libav.h>

#if defined(VK_USE_64_BIT_PTR_DEFINES) && VK_USE_64_BIT_PTR_DEFINES == 1
#define vk_handle_to_u64(h) ((uint64_t)(uintptr_t)(h))
#else
#define vk_handle_to_u64(h) ((uint64_t)(h))
#endif

#define VIDEO_VK_MAX_QUEUES 64

enum {
    VIDEO_VK_DECODE_SOFTWARE = 0,
    VIDEO_VK_DECODE_VULKAN = 1,
    VIDEO_VK_DECODE_NVDEC = 2,
    VIDEO_VK_DECODE_VAAPI = 3,
};

typedef struct {
    uint32_t queue_flags;
    uint32_t queue_count;
    uint32_t video_caps;
} VideoVkQueueFamily;

typedef struct {
    uint32_t api_version;
    uint32_t vendor_id;
    uint32_t queue_family_count;
    uint32_t internal_sync_supported;
    uint32_t ffmpeg_sync_queues;
    VideoVkQueueFamily families[VIDEO_VK_MAX_QUEUES];
} VideoVkProbe;

typedef struct {
    uint32_t family_index;
    uint32_t queue_count;
} VideoVkQueueCreate;

typedef struct {
    uint32_t family_index;
    uint32_t num_queues;
    uint32_t flags;
    uint32_t video_caps;
} VideoVkFfmpegQueue;

typedef struct {
    uint32_t graphics_family;
    uint32_t host_queue;
    uint32_t queue_create_flags;
    uint32_t has_drm_ext;
    uint32_t create_queue_count;
    uint32_t ffmpeg_queue_count;
    VideoVkQueueCreate create_queues[VIDEO_VK_MAX_QUEUES];
    VideoVkFfmpegQueue ffmpeg_queues[VIDEO_VK_MAX_QUEUES];
} VideoVkPlan;

// vulkan.rs mirrors these layouts and Vulkan constants without bindgen.
_Static_assert(sizeof(VideoVkProbe) == 20 + VIDEO_VK_MAX_QUEUES * 12, "vulkan.rs RawVkProbe");
_Static_assert(sizeof(VideoVkPlan) == 24 + VIDEO_VK_MAX_QUEUES * 24, "vulkan.rs RawVkPlan");
_Static_assert(VK_QUEUE_GRAPHICS_BIT == 0x1 && VK_QUEUE_COMPUTE_BIT == 0x2 &&
                   VK_QUEUE_TRANSFER_BIT == 0x4 && VK_QUEUE_VIDEO_DECODE_BIT_KHR == 0x20,
               "vulkan.rs queue flags");
_Static_assert(VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR == 0x4,
               "vulkan.rs queue create flag");
_Static_assert(VK_VIDEO_CODEC_OPERATION_DECODE_H264_BIT_KHR == 1 &&
                   VK_VIDEO_CODEC_OPERATION_DECODE_H265_BIT_KHR == 2 &&
                   VK_VIDEO_CODEC_OPERATION_DECODE_AV1_BIT_KHR == 4 &&
                   VK_VIDEO_CODEC_OPERATION_DECODE_VP9_BIT_KHR == 8,
               "vulkan.rs decode operations");
_Static_assert(VK_API_VERSION_1_3 == ((1u << 22) | (3u << 12)), "vulkan.rs API version");

typedef struct {
    pl_log log;
    pl_gpu gpu;
    VkDevice handle;
    const char **extensions;
    int count;
    pl_vulkan vk;
    AVBufferRef *hw;
    pthread_mutex_t decode_lock;
    VkDeviceQueueCreateFlags flags;
    int has_drm_ext;
} Device;

typedef struct {
    pl_tex texture;
    pl_vulkan_sem ready;
    int width, height, hdr;
} Slot;

// Waits issued by the host swapchain must exclude concurrent FFmpeg and
// libplacebo submissions, even though they use separate queues.
int video_device_wait_idle(Device *d) {
    if (!d || !d->handle || !d->vk)
        return VK_ERROR_INITIALIZATION_FAILED;
    pl_vulkan vk = d->vk;
    if (d->flags)
        return vkDeviceWaitIdle(d->handle);
    pthread_mutex_lock(&d->decode_lock);
    vk->lock_queue(vk, vk->queue_graphics.index, 0);
    VkResult result = vkDeviceWaitIdle(d->handle);
    vk->unlock_queue(vk, vk->queue_graphics.index, 0);
    pthread_mutex_unlock(&d->decode_lock);
    return result;
}

void video_device_free(Device *d) {
    if (!d)
        return;
    av_buffer_unref(&d->hw);
    pl_vulkan_destroy(&d->vk);
    if (d->handle)
        vkDestroyDevice(d->handle, NULL);
    pl_log_destroy(&d->log);
    pthread_mutex_destroy(&d->decode_lock);
    free(d->extensions);
    free(d);
}

#if FF_API_VULKAN_SYNC_QUEUES
static void lock_queue(AVHWDeviceContext *dev, uint32_t family, uint32_t idx) {
    Device *d = dev->user_opaque;
    pl_vulkan vk = d->vk;
    if (family == vk->queue_graphics.index)
        vk->lock_queue(vk, family, idx);
    else
        pthread_mutex_lock(&d->decode_lock);
}
static void unlock_queue(AVHWDeviceContext *dev, uint32_t family, uint32_t idx) {
    Device *d = dev->user_opaque;
    pl_vulkan vk = d->vk;
    if (family == vk->queue_graphics.index)
        vk->unlock_queue(vk, family, idx);
    else
        pthread_mutex_unlock(&d->decode_lock);
}
#endif

// Query raw Vulkan physical-device capabilities for the Rust queue/device planner.
int video_vulkan_probe(uint64_t physical_raw, int query_internal_sync, VideoVkProbe *out) {
    if (!physical_raw || !out)
        return -1;
    VkPhysicalDevice physical = (VkPhysicalDevice)(uintptr_t)physical_raw;
    memset(out, 0, sizeof(*out));
    VkPhysicalDeviceProperties hardware = {0};
    vkGetPhysicalDeviceProperties(physical, &hardware);
    out->api_version = hardware.apiVersion;
    out->vendor_id = hardware.vendorID;
#if FF_API_VULKAN_SYNC_QUEUES
    out->ffmpeg_sync_queues = 1;
#else
    out->ffmpeg_sync_queues = 0;
#endif
    uint32_t n = 0;
    vkGetPhysicalDeviceQueueFamilyProperties2(physical, &n, NULL);
    out->queue_family_count = n;
    if (!n || n > VIDEO_VK_MAX_QUEUES)
        return 0;
    VkQueueFamilyProperties2 props[VIDEO_VK_MAX_QUEUES] = {0};
    VkQueueFamilyVideoPropertiesKHR videos[VIDEO_VK_MAX_QUEUES] = {0};
    for (unsigned i = 0; i < n; i++) {
        props[i].sType = VK_STRUCTURE_TYPE_QUEUE_FAMILY_PROPERTIES_2;
        props[i].pNext = &videos[i];
        videos[i].sType = VK_STRUCTURE_TYPE_QUEUE_FAMILY_VIDEO_PROPERTIES_KHR;
    }
    vkGetPhysicalDeviceQueueFamilyProperties2(physical, &n, props);
    out->queue_family_count = n;
    for (unsigned i = 0; i < n; i++) {
        out->families[i].queue_flags = props[i].queueFamilyProperties.queueFlags;
        out->families[i].queue_count = props[i].queueFamilyProperties.queueCount;
        out->families[i].video_caps = videos[i].videoCodecOperations;
    }
    if (query_internal_sync) {
        VkPhysicalDeviceInternallySynchronizedQueuesFeaturesKHR internal = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_INTERNALLY_SYNCHRONIZED_QUEUES_FEATURES_KHR};
        VkPhysicalDeviceFeatures2 caps = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &internal};
        vkGetPhysicalDeviceFeatures2(physical, &caps);
        out->internal_sync_supported = internal.internallySynchronizedQueues ? 1 : 0;
    }
    return 0;
}

// Defense in depth for the Rust planner: reject any plan that would index past
// `priorities`/`queues`, repeat a queue family (VUID-VkDeviceCreateInfo-
// queueFamilyIndex-02802), or export to FFmpeg a queue that was never created.
int video_vk_plan_valid(const VideoVkPlan *plan) {
    if (!plan || plan->create_queue_count == 0 || plan->create_queue_count > VIDEO_VK_MAX_QUEUES ||
        plan->ffmpeg_queue_count == 0 || plan->ffmpeg_queue_count > VIDEO_VK_MAX_QUEUES ||
        plan->host_queue > 1 || plan->graphics_family >= VIDEO_VK_MAX_QUEUES)
        return 0;
    if (plan->queue_create_flags != 0 &&
        plan->queue_create_flags != VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR)
        return 0;
    // Shared host/libplacebo queue 0 is only sound with internal synchronization.
    if (plan->host_queue == 0 && !plan->queue_create_flags)
        return 0;
    uint32_t created[VIDEO_VK_MAX_QUEUES] = {0};
    for (uint32_t i = 0; i < plan->create_queue_count; i++) {
        uint32_t family = plan->create_queues[i].family_index;
        uint32_t qcount = plan->create_queues[i].queue_count;
        if (family >= VIDEO_VK_MAX_QUEUES || created[family] || qcount == 0 || qcount > 2)
            return 0;
        if (family == plan->graphics_family && qcount != plan->host_queue + 1)
            return 0;
        created[family] = qcount;
    }
    if (!created[plan->graphics_family])
        return 0;
    uint64_t exported = 0;
    for (uint32_t i = 0; i < plan->ffmpeg_queue_count; i++) {
        const VideoVkFfmpegQueue *q = &plan->ffmpeg_queues[i];
        if (q->family_index >= VIDEO_VK_MAX_QUEUES || (exported >> q->family_index & 1) ||
            q->num_queues == 0 || q->num_queues > created[q->family_index] || q->flags == 0)
            return 0;
        exported |= UINT64_C(1) << q->family_index;
    }
    return 1;
}

// Create the shared VkDevice, libplacebo Vulkan wrapper, and FFmpeg hwdevice
// following the queue/sync plan validated by Rust.
Device *video_device_create(uint64_t instance_raw, uint64_t physical_raw,
                            const char *const *extensions, int count,
                            const VkPhysicalDeviceFeatures2 *features, const VideoVkPlan *plan,
                            uint64_t *out) {
    if (!instance_raw || !physical_raw || count < 0 || (count > 0 && !extensions) || !features ||
        !out || !video_vk_plan_valid(plan))
        return NULL;
    VkInstance instance = (VkInstance)(uintptr_t)instance_raw;
    VkPhysicalDevice physical = (VkPhysicalDevice)(uintptr_t)physical_raw;
    Device *d = calloc(1, sizeof(*d));
    if (!d)
        return NULL;
    if (pthread_mutex_init(&d->decode_lock, NULL)) {
        free(d);
        return NULL;
    }
    d->log = pl_log_create(PL_API_VER, pl_log_params(.log_cb = pl_log_simple,
                                                     .log_level = PL_LOG_WARN, .log_priv = stderr));
    if (count > 0) {
        d->extensions = calloc((size_t)count, sizeof(*extensions));
        if (!d->extensions)
            goto fail;
        memcpy(d->extensions, extensions, (size_t)count * sizeof(*extensions));
    }
    d->count = count;
    d->flags = plan->queue_create_flags;
    d->has_drm_ext = plan->has_drm_ext != 0;

    // All enabled queue families use the same flags. FFmpeg, libplacebo
    // and the host must each retrieve flagged queues with vkGetDeviceQueue2.
    const float priorities[2] = {1.0f, 1.0f};
    VkDeviceQueueCreateInfo queues[VIDEO_VK_MAX_QUEUES] = {0};
    for (uint32_t i = 0; i < plan->create_queue_count; i++) {
        queues[i] = (VkDeviceQueueCreateInfo){
            .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            .queueFamilyIndex = plan->create_queues[i].family_index,
            .flags = d->flags,
            .queueCount = plan->create_queues[i].queue_count,
            .pQueuePriorities = priorities};
    }

    VkPhysicalDeviceFeatures2 all = *features;
    VkPhysicalDeviceHostQueryResetFeatures reset = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_HOST_QUERY_RESET_FEATURES,
        .hostQueryReset = VK_TRUE,
        .pNext = all.pNext};
    VkPhysicalDeviceSynchronization2Features sync = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES,
        .synchronization2 = VK_TRUE,
        .pNext = &reset};
    all.pNext = &sync;
    VkPhysicalDeviceInternallySynchronizedQueuesFeaturesKHR internal = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_INTERNALLY_SYNCHRONIZED_QUEUES_FEATURES_KHR,
        .internallySynchronizedQueues = VK_TRUE};
    if (d->flags) {
        internal.pNext = all.pNext;
        all.pNext = &internal;
    }
    VkDeviceCreateInfo create = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                                 .pNext = &all,
                                 .queueCreateInfoCount = plan->create_queue_count,
                                 .pQueueCreateInfos = queues,
                                 .enabledExtensionCount = (uint32_t)count,
                                 .ppEnabledExtensionNames = extensions};
    if (vkCreateDevice(physical, &create, NULL, &d->handle) != VK_SUCCESS)
        goto fail;
    struct pl_vulkan_queue graphics = {
        .index = plan->graphics_family, .count = 1, .flags = d->flags};
    d->vk = pl_vulkan_import(
        d->log,
        pl_vulkan_import_params(.instance = instance, .phys_device = physical, .device = d->handle,
                                .features = &all, .extensions = extensions, .num_extensions = count,
                                .queue_graphics = graphics, .queue_compute = graphics,
                                .queue_transfer = graphics));
    pl_vulkan vk = d->vk;
    if (!vk)
        goto fail;
    d->gpu = vk->gpu;
    d->hw = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_VULKAN);
    if (!d->hw)
        goto fail;
    AVHWDeviceContext *dev = (void *)d->hw->data;
    dev->user_opaque = d;
    AVVulkanDeviceContext *v = dev->hwctx;
    v->get_proc_addr = vkGetInstanceProcAddr;
    v->inst = instance;
    v->phys_dev = physical;
    v->act_dev = vk->device;
    v->device_features = *vk->features;
    v->queue_flags = d->flags;
    v->enabled_dev_extensions = d->extensions;
    v->nb_enabled_dev_extensions = d->count;
#if FF_API_VULKAN_SYNC_QUEUES
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wdeprecated-declarations"
    if (!d->flags) {
        v->lock_queue = lock_queue;
        v->unlock_queue = unlock_queue;
    }
#pragma GCC diagnostic pop
#endif
    if (plan->ffmpeg_queue_count > FF_ARRAY_ELEMS(v->qf))
        goto fail;
    for (uint32_t i = 0; i < plan->ffmpeg_queue_count; i++) {
        v->qf[v->nb_qf++] = (AVVulkanDeviceQueueFamily){
            .idx = (int)plan->ffmpeg_queues[i].family_index,
            .num = (int)plan->ffmpeg_queues[i].num_queues,
            .flags = (VkQueueFlagBits)plan->ffmpeg_queues[i].flags,
            .video_caps = (VkVideoCodecOperationFlagBitsKHR)plan->ffmpeg_queues[i].video_caps};
    }
    if (av_hwdevice_ctx_init(d->hw) < 0)
        goto fail;
    *out = vk_handle_to_u64(vk->device);
    return d;
fail:
    video_device_free(d);
    return NULL;
}

void video_slot_free(Device *d, Slot *s) {
    if (!d || !s)
        return;
    if (d->vk && d->vk->gpu) {
        pl_gpu gpu = d->vk->gpu;
        if (s->ready.value) {
            VkSemaphoreWaitInfo wait = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
                                        .semaphoreCount = 1,
                                        .pSemaphores = &s->ready.sem,
                                        .pValues = &s->ready.value};
            vkWaitSemaphores(d->vk->device, &wait, UINT64_MAX);
        }
        // Destroy the texture before finishing: pl_vulkan_release_ex can retain
        // a wait on ready.sem even when the subsequent render failed. Waiting
        // for its last signaled value alone does not retire that dependency.
        pl_tex_destroy(gpu, &s->texture);
        pl_gpu_finish(gpu);
        pl_vulkan_sem_destroy(gpu, &s->ready.sem);
    }
    free(s);
}

static void pass_time(void *priv, const struct pl_render_info *info) {
    *(uint64_t *)priv += info->pass->last;
}
