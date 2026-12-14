// VideoToolbox decoder setup is owned by FFmpeg. Rust owns the Metal objects.
typedef struct {
    AVBufferRef *hw;
} Device;

void video_device_free(Device *d) {
    if (d) {
        av_buffer_unref(&d->hw);
        free(d);
    }
}

Device *video_metal_import(void) {
    Device *d = calloc(1, sizeof(*d));
    if (d && av_hwdevice_ctx_create(&d->hw, AV_HWDEVICE_TYPE_VIDEOTOOLBOX, NULL, NULL, 0) < 0) {
        video_device_free(d);
        return NULL;
    }
    return d;
}
