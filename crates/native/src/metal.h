#import <CoreImage/CoreImage.h>
#import <Metal/Metal.h>
#import <CoreVideo/CoreVideo.h>
typedef struct {
    AVBufferRef *hw;
    void *queue, *context;
} Device;
typedef struct {
    void *texture;
} Slot;

void video_device_free(Device *d) {
    if (!d)
        return;
    av_buffer_unref(&d->hw);
    if (d->context)
        CFRelease(d->context);
    if (d->queue)
        CFRelease(d->queue);
    free(d);
}
void video_slot_free(Device *d, Slot *slot) {
    (void)d;
    if (slot) {
        if (slot->texture)
            CFRelease(slot->texture);
        free(slot);
    }
}
Device *video_platform_new(void *raw, void *unused) {
    (void)unused;
    if (!raw)
        return NULL;
    @autoreleasepool {
        id<MTLDevice> device = (__bridge id<MTLDevice>)raw;
        Device *d = calloc(1, sizeof(*d));
        if (!d)
            return NULL;
        d->queue = (__bridge_retained void *)[device newCommandQueue];
        d->context = (__bridge_retained void *)[CIContext contextWithMTLDevice:device];
        if (!d->queue || !d->context ||
            av_hwdevice_ctx_create(&d->hw, AV_HWDEVICE_TYPE_VIDEOTOOLBOX, NULL, NULL, 0) < 0) {
            video_device_free(d);
            return NULL;
        }
        return d;
    }
}
