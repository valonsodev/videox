// D3D11VA decode and libplacebo rendering on the host DX12 adapter.
// Shared resources may be reused only after the host retires a texture.
// Simultaneous-access textures decay to COMMON on completion of DX12 work.
#include <d3d11_4.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libplacebo/d3d11.h>
#include <libplacebo/renderer.h>
#include <libplacebo/utils/libav.h>

typedef struct {
    pl_d3d11 pl;
    pl_log log;
    AVBufferRef *hw;
    pl_gpu gpu;
} Device;
void video_device_free(Device *d) {
    if (!d)
        return;
    pl_d3d11_destroy(&d->pl);
    pl_log_destroy(&d->log);
    av_buffer_unref(&d->hw);
    free(d);
}

// FFmpeg owns one additional reference to the multithreaded D3D11 device.
// It obtains its immediate context during av_hwdevice_ctx_init.
Device *video_d3d_import(ID3D11Device *device) {
    Device *d = calloc(1, sizeof(*d));
    if (!d)
        return NULL;
    d->hw = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
    if (!d->hw)
        goto fail;
    AVHWDeviceContext *dev = (void *)d->hw->data;
    AVD3D11VADeviceContext *hw = dev->hwctx;
    ID3D11Device_AddRef(device);
    hw->device = device;
    hw->BindFlags = D3D11_BIND_SHADER_RESOURCE;
    if (av_hwdevice_ctx_init(d->hw) < 0)
        goto fail;
    d->log = pl_log_create(PL_API_VER, pl_log_params(.log_cb = pl_log_simple, .log_priv = stderr,
                                                     .log_level = PL_LOG_WARN));
    d->pl = pl_d3d11_create(d->log, pl_d3d11_params(.device = hw->device));
    if (!d->pl || !d->pl->gpu)
        goto fail;
    d->gpu = d->pl->gpu;
    return d;
fail:
    video_device_free(d);
    return NULL;
}
