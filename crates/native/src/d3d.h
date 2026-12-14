// D3D11VA decode and libplacebo rendering on the host DX12 adapter.
// Shared resources may be reused only after the host retires a texture.
// Simultaneous-access textures decay to COMMON on completion of DX12 work.
#include <d3d11_4.h>
#include <dxgi1_4.h>
#include <d3d12.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libplacebo/d3d11.h>
#include <libplacebo/renderer.h>
#include <libplacebo/utils/libav.h>

typedef struct {
    ID3D12Device *host;
    ID3D12CommandQueue *queue;
    ID3D12Fence *fence;
    ID3D11Fence *signal;
    ID3D11Device5 *device;
    ID3D11DeviceContext4 *ctx;
    uint64_t value;
    pl_d3d11 pl;
    pl_log log;
    AVBufferRef *hw;
    pl_gpu gpu;
} Device;
typedef struct {
    ID3D12Resource *texture;
    ID3D11Texture2D *shared;
    int width, height, hdr;
} Slot;

void video_slot_free(Device *d, Slot *slot) {
    (void)d;
    if (slot) {
        if (slot->shared)
            ID3D11Texture2D_Release(slot->shared);
        if (slot->texture)
            ID3D12Resource_Release(slot->texture);
        free(slot);
    }
}
void video_device_free(Device *d) {
    if (!d)
        return;
    pl_d3d11_destroy(&d->pl);
    pl_log_destroy(&d->log);
    av_buffer_unref(&d->hw);
    if (d->signal)
        ID3D11Fence_Release(d->signal);
    if (d->fence)
        ID3D12Fence_Release(d->fence);
    if (d->ctx)
        ID3D11DeviceContext4_Release(d->ctx);
    if (d->device)
        ID3D11Device5_Release(d->device);
    free(d);
}
Device *video_platform_new(ID3D12Device *host, ID3D12CommandQueue *queue) {
    if (!host || !queue)
        return NULL;
    Device *d = calloc(1, sizeof(*d));
    if (!d)
        return NULL;
    d->host = host;
    d->queue = queue;
    IDXGIFactory4 *factory = NULL;
    IDXGIAdapter *adapter = NULL;
    HANDLE handle = NULL;
    d->hw = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
    if (!d->hw)
        goto fail;
    AVHWDeviceContext *dev = (void *)d->hw->data;
    AVD3D11VADeviceContext *hw = dev->hwctx;
    if (FAILED(CreateDXGIFactory1(&IID_IDXGIFactory4, (void **)&factory)))
        goto fail;
    // C++ returns this struct through a hidden pointer. Call the vtable slot
    // with that pointer explicitly: the Windows SDK and MinGW agree on it.
    LUID luid;
    host->lpVtbl->GetAdapterLuid(host, &luid);
    if (FAILED(
            IDXGIFactory4_EnumAdapterByLuid(factory, luid, &IID_IDXGIAdapter, (void **)&adapter)))
        goto fail;
    if (FAILED(D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, NULL,
                                 D3D11_CREATE_DEVICE_VIDEO_SUPPORT, NULL, 0, D3D11_SDK_VERSION,
                                 &hw->device, NULL, &hw->device_context)))
        goto fail;
    hw->BindFlags = D3D11_BIND_SHADER_RESOURCE;
    if (av_hwdevice_ctx_init(d->hw) < 0)
        goto fail;
    if (FAILED(ID3D11Device_QueryInterface(hw->device, &IID_ID3D11Device5, (void **)&d->device)) ||
        FAILED(ID3D11DeviceContext_QueryInterface(hw->device_context, &IID_ID3D11DeviceContext4,
                                                  (void **)&d->ctx)))
        goto fail;
    if (FAILED(ID3D12Device_CreateFence(host, 0, D3D12_FENCE_FLAG_SHARED, &IID_ID3D12Fence,
                                        (void **)&d->fence)) ||
        FAILED(ID3D12Device_CreateSharedHandle(host, (ID3D12DeviceChild *)d->fence, NULL,
                                               GENERIC_ALL, NULL, &handle)) ||
        FAILED(ID3D11Device5_OpenSharedFence(d->device, handle, &IID_ID3D11Fence,
                                             (void **)&d->signal)))
        goto fail;
    d->log = pl_log_create(PL_API_VER, pl_log_params(.log_cb = pl_log_simple, .log_priv = stderr,
                                                     .log_level = PL_LOG_WARN));
    d->pl = pl_d3d11_create(d->log, pl_d3d11_params(.device = hw->device));
    if (!d->pl || !d->pl->gpu)
        goto fail;
    d->gpu = d->pl->gpu;
    CloseHandle(handle);
    IDXGIAdapter_Release(adapter);
    IDXGIFactory4_Release(factory);
    return d;
fail:
    if (handle)
        CloseHandle(handle);
    if (adapter)
        IDXGIAdapter_Release(adapter);
    if (factory)
        IDXGIFactory4_Release(factory);
    video_device_free(d);
    return NULL;
}
static void pass_time(void *priv, const struct pl_render_info *info) {
    *(uint64_t *)priv += info->pass->last;
}
