#include <dlfcn.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>

// Resolve the CUDA ordinal in this process, respecting CUDA_VISIBLE_DEVICES.
// The driver is loaded only on NVIDIA. No CUDA SDK is required to build.
static AVBufferRef *cuda_for_uuid(const uint8_t uuid[VK_UUID_SIZE]) {
    typedef struct {
        char bytes[16];
    } DriverUuid;
    void *lib = dlopen("libcuda.so.1", RTLD_LOCAL | RTLD_NOW);
    if (!lib)
        return NULL;
    int (*init)(unsigned) = dlsym(lib, "cuInit");
    int (*count)(int *) = dlsym(lib, "cuDeviceGetCount");
    int (*device)(int *, int) = dlsym(lib, "cuDeviceGet");
    int (*get_uuid)(DriverUuid *, int) = dlsym(lib, "cuDeviceGetUuid_v2");
    if (!get_uuid)
        get_uuid = dlsym(lib, "cuDeviceGetUuid");
    AVBufferRef *result = NULL;
    int n = 0;
    if (init && count && device && get_uuid && !init(0) && !count(&n)) {
        for (int i = 0; i < n; i++) {
            int dev;
            DriverUuid id;
            if (device(&dev, i) || get_uuid(&id, dev) || memcmp(id.bytes, uuid, VK_UUID_SIZE))
                continue;
            char ordinal[16];
            snprintf(ordinal, sizeof(ordinal), "%d", i);
            av_hwdevice_ctx_create(&result, AV_HWDEVICE_TYPE_CUDA, ordinal, NULL, 0);
            break;
        }
    }
    dlclose(lib);
    return result;
}

static AVBufferRef *matched_device(Device *d, bool nvidia) {
    VkPhysicalDeviceIDProperties id = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
    VkPhysicalDeviceDrmPropertiesEXT drm = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT};
    for (int i = 0; i < d->count; i++) {
        if (!strcmp(d->extensions[i], VK_EXT_PHYSICAL_DEVICE_DRM_EXTENSION_NAME))
            id.pNext = &drm;
    }
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                                         .pNext = &id};
    vkGetPhysicalDeviceProperties2(d->vk->phys_device, &props);
    if (nvidia)
        return cuda_for_uuid(id.deviceUUID);

    AVBufferRef *result = NULL;
    if (drm.hasRender) {
        char path[80];
        snprintf(path, sizeof(path), "/dev/dri/renderD%lld", (long long)drm.renderMinor);
        struct stat st;
        if (!stat(path, &st) && S_ISCHR(st.st_mode) && major(st.st_rdev) == drm.renderMajor &&
            minor(st.st_rdev) == drm.renderMinor)
            av_hwdevice_ctx_create(&result, AV_HWDEVICE_TYPE_VAAPI, path, NULL, 0);
    }
    // A derived context must come from the selected Vulkan physical device.
    // Never open the system default node when matching is unavailable.
    if (!result)
        av_hwdevice_ctx_create_derived(&result, AV_HWDEVICE_TYPE_VAAPI, d->hw, 0);
    return result;
}

// Pick a hardware decoder that can feed the Vulkan renderer. FFmpeg verifies
// the actual stream profile and retries get_format without failed formats.
static AVBufferRef *decoder_device(Device *d, enum AVCodecID codec) {
    const char *extension = NULL;
    switch (codec) {
    case AV_CODEC_ID_H264:
        extension = "VK_KHR_video_decode_h264";
        break;
    case AV_CODEC_ID_HEVC:
        extension = "VK_KHR_video_decode_h265";
        break;
    case AV_CODEC_ID_AV1:
        extension = "VK_KHR_video_decode_av1";
        break;
    case AV_CODEC_ID_VP9:
        extension = "VK_KHR_video_decode_vp9";
        break;
    default:
        break;
    }
    const char *test = getenv("WGPU_VIDEO_DECODER");
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(d->vk->phys_device, &props);
    // NVIDIA supports coincident output/DPB without separate reference
    // images on some profiles. FFmpeg 9 allocates separate images anyway.
    // Prefer NVDEC and an explicit device-to-device transfer on this vendor.
    if (extension && !test && props.vendorID != 0x10de) {
        for (int i = 0; i < d->count; i++)
            if (!strcmp(extension, d->extensions[i]))
                return av_buffer_ref(d->hw);
    }
    if (test && !strcmp(test, "software"))
        return NULL;
    return matched_device(d, props.vendorID == 0x10de);
}

// CUDA's FFmpeg transfer is a device-to-device copy into exportable Vulkan
// images. Disable multiplane allocation as required by the CUDA import API.
static AVFrame *cuda_to_vulkan(Decoder *d, AVFrame *f) {
    AVHWFramesContext *source = (void *)f->hw_frames_ctx->data;
    if (d->interop) {
        AVHWFramesContext *ctx = (void *)d->interop->data;
        if (ctx->width != f->width || ctx->height != f->height ||
            ctx->sw_format != source->sw_format)
            av_buffer_unref(&d->interop);
    }
    if (!d->interop) {
        d->interop = av_hwframe_ctx_alloc(d->device->hw);
        if (!d->interop)
            return NULL;
        AVHWFramesContext *ctx = (void *)d->interop->data;
        ctx->format = AV_PIX_FMT_VULKAN;
        ctx->sw_format = source->sw_format;
        ctx->width = f->width;
        ctx->height = f->height;
        AVVulkanFramesContext *vk = ctx->hwctx;
        vk->flags = AV_VK_FRAME_FLAG_DISABLE_MULTIPLANE;
        int err = av_hwframe_ctx_init(d->interop);
        if (err < 0) {
            av_buffer_unref(&d->interop);
            return NULL;
        }
    }
    av_frame_unref(d->mapped);
    int r = av_hwframe_get_buffer(d->interop, d->mapped, 0);
    if (r < 0) {
        return NULL;
    }
    r = av_hwframe_transfer_data(d->mapped, f, 0);
    if (r < 0) {
        return NULL;
    }
    if (av_frame_copy_props(d->mapped, f) < 0)
        return NULL;
    return d->mapped;
}
