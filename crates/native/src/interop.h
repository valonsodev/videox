#include <sys/stat.h>
#include <sys/sysmacros.h>

static AVBufferRef *matched_device(Device *d) {
    AVBufferRef *result = NULL;
    if (d->has_render) {
        char path[80];
        snprintf(path, sizeof(path), "/dev/dri/renderD%lld", (long long)d->render_minor);
        struct stat st;
        if (!stat(path, &st) && S_ISCHR(st.st_mode) && major(st.st_rdev) == d->render_major &&
            minor(st.st_rdev) == d->render_minor)
            av_hwdevice_ctx_create(&result, AV_HWDEVICE_TYPE_VAAPI, path, NULL, 0);
    }
    // A derived context must come from the selected Vulkan physical device.
    // Never open the system default node when matching is unavailable.
    if (!result)
        av_hwdevice_ctx_create_derived(&result, AV_HWDEVICE_TYPE_VAAPI, d->hw, 0);
    return result;
}

// Pick a hardware decoder matching the backend policy resolved in Rust.
// FFmpeg verifies the actual stream profile and retries get_format without failed formats.
static AVBufferRef *decoder_device(Device *d, int backend, int ordinal) {
    switch (backend) {
    case VIDEO_VK_DECODE_VULKAN:
        return av_buffer_ref(d->hw);
    case VIDEO_VK_DECODE_NVDEC: {
        if (ordinal < 0)
            return NULL;
        char name[16];
        snprintf(name, sizeof(name), "%d", ordinal);
        AVBufferRef *result = NULL;
        av_hwdevice_ctx_create(&result, AV_HWDEVICE_TYPE_CUDA, name, NULL, 0);
        return result;
    }
    case VIDEO_VK_DECODE_VAAPI:
        return matched_device(d);
    case VIDEO_VK_DECODE_SOFTWARE:
    default:
        return NULL;
    }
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
