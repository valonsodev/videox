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

typedef struct {
    pl_log log;
    pl_gpu gpu;
    VkDevice handle;
    const char **extensions;
    int count;
    pl_vulkan vk;
    AVBufferRef *hw;
    pthread_mutex_t decode_lock;
    uint32_t host_queue;
    VkDeviceQueueCreateFlags flags;
} Device;

typedef struct {
    pl_tex texture;
    pl_vulkan_sem ready;
    int width, height, hdr;
} Slot;

uint32_t video_host_queue(Device *d) { return d->host_queue; }
int video_internal_sync(Device *d) { return d->flags != 0; }

// Waits issued by the host swapchain must exclude concurrent FFmpeg and
// libplacebo submissions, even though they use separate queues.
int video_device_wait_idle(Device *d) {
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

Device *video_device_new(uint64_t instance_raw, uint64_t physical_raw,
                         const char *const *extensions, int count,
                         const VkPhysicalDeviceFeatures2 *features, uint64_t *out,
                         uint32_t *family) {
    if (!instance_raw || !physical_raw || count < 0 || (count > 0 && !extensions) || !features ||
        !out || !family)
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
    VkPhysicalDeviceProperties hardware;
    vkGetPhysicalDeviceProperties(physical, &hardware);
    if (hardware.apiVersion < VK_API_VERSION_1_3)
        goto fail;
    uint32_t n = 0;
    vkGetPhysicalDeviceQueueFamilyProperties2(physical, &n, NULL);
    if (n > 64 || !n)
        goto fail;
    VkQueueFamilyProperties2 props[64] = {0};
    VkQueueFamilyVideoPropertiesKHR videos[64] = {0};
    for (unsigned i = 0; i < n; i++) {
        props[i].sType = VK_STRUCTURE_TYPE_QUEUE_FAMILY_PROPERTIES_2;
        props[i].pNext = &videos[i];
        videos[i].sType = VK_STRUCTURE_TYPE_QUEUE_FAMILY_VIDEO_PROPERTIES_KHR;
    }
    vkGetPhysicalDeviceQueueFamilyProperties2(physical, &n, props);
    // All enabled queue families use the same flags. FFmpeg, libplacebo
    // and the host must each retrieve flagged queues with vkGetDeviceQueue2.
    VkPhysicalDeviceInternallySynchronizedQueuesFeaturesKHR internal = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_INTERNALLY_SYNCHRONIZED_QUEUES_FEATURES_KHR};
    for (int i = 0; i < count; i++) {
        if (!strcmp(extensions[i], VK_KHR_INTERNALLY_SYNCHRONIZED_QUEUES_EXTENSION_NAME)) {
            VkPhysicalDeviceFeatures2 caps = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
                                              .pNext = &internal};
            vkGetPhysicalDeviceFeatures2(physical, &caps);
        }
    }
    const char *mode = getenv("WGPU_VIDEO_QUEUE");
    bool shared = mode && !strcmp(mode, "shared");
    *family = UINT32_MAX;
    for (unsigned i = 0; i < n; i++) {
        VkQueueFamilyProperties q = props[i].queueFamilyProperties;
        unsigned both = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
        if ((q.queueFlags & both) != both || !q.queueCount)
            continue;
        if (*family == UINT32_MAX || q.queueCount >= 2)
            *family = i;
        if (q.queueCount >= 2)
            break;
    }
    if (*family == UINT32_MAX)
        goto fail;
    shared |= props[*family].queueFamilyProperties.queueCount < 2;
    d->host_queue = shared ? 0 : 1;
    // Once the FFmpeg queue lock callbacks disappear, even the dedicated
    // media queue needs internal synchronization with libplacebo.
    bool need_internal = shared;
#if !FF_API_VULKAN_SYNC_QUEUES
    need_internal = true;
#endif
    if (need_internal) {
        if (!internal.internallySynchronizedQueues)
            goto fail;
        d->flags = VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR;
    }
    const float priorities[] = {1.0f, 1.0f};
    VkDeviceQueueCreateInfo queues[64] = {0};
    unsigned active = 0;
    for (unsigned i = 0; i < n; i++) {
        VkQueueFamilyProperties q = props[i].queueFamilyProperties;
        if (i != *family && !(q.queueFlags & VK_QUEUE_VIDEO_DECODE_BIT_KHR))
            continue;
        queues[active++] =
            (VkDeviceQueueCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                      .queueFamilyIndex = i,
                                      .flags = d->flags,
                                      .queueCount = i == *family ? d->host_queue + 1 : 1,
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
    if (d->flags) {
        internal.pNext = all.pNext;
        all.pNext = &internal;
    }
    VkDeviceCreateInfo create = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                                 .pNext = &all,
                                 .queueCreateInfoCount = active,
                                 .pQueueCreateInfos = queues,
                                 .enabledExtensionCount = count,
                                 .ppEnabledExtensionNames = extensions};
    if (vkCreateDevice(physical, &create, NULL, &d->handle) != VK_SUCCESS)
        goto fail;
    struct pl_vulkan_queue graphics = {.index = *family, .count = 1, .flags = d->flags};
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
    for (unsigned i = 0; i < n; i++) {
        VkQueueFlags flags = props[i].queueFamilyProperties.queueFlags;
        VkQueueFlags used = flags & VK_QUEUE_VIDEO_DECODE_BIT_KHR;
        if (i == vk->queue_graphics.index)
            used |= VK_QUEUE_GRAPHICS_BIT;
        if (i == vk->queue_compute.index)
            used |= VK_QUEUE_COMPUTE_BIT;
        if (i == vk->queue_transfer.index)
            used |= VK_QUEUE_TRANSFER_BIT;
        if (used && v->nb_qf < (int)FF_ARRAY_ELEMS(v->qf))
            v->qf[v->nb_qf++] = (AVVulkanDeviceQueueFamily){
                .idx = i, .num = 1, .flags = used, .video_caps = videos[i].videoCodecOperations};
    }
    if (av_hwdevice_ctx_init(d->hw) < 0)
        goto fail;
    *out = (uint64_t)(uintptr_t)vk->device;
    return d;
fail:
    video_device_free(d);
    return NULL;
}

void video_slot_free(Device *d, Slot *s) {
    if (!s)
        return;
    pl_gpu gpu = d->vk->gpu;
    if (s->ready.value) {
        VkSemaphoreWaitInfo wait = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
                                    .semaphoreCount = 1,
                                    .pSemaphores = &s->ready.sem,
                                    .pValues = &s->ready.value};
        vkWaitSemaphores(d->vk->device, &wait, UINT64_MAX);
    }
    // A failed render may have queued work that waits on ready.sem without
    // signaling a new value, so the wait above does not cover it.
    pl_gpu_finish(gpu);
    pl_tex_destroy(gpu, &s->texture);
    pl_vulkan_sem_destroy(gpu, &s->ready.sem);
    free(s);
}

static void pass_time(void *priv, const struct pl_render_info *info) {
    *(uint64_t *)priv += info->pass->last;
}
