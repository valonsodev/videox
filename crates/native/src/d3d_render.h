static int render_gpu(Decoder *d, Output *o, Slot **slot, int hdr, int64_t delay) {
    Device *dev = d->device;
    AVFrame *f = d->frame;
    if (f->format != AV_PIX_FMT_D3D11 || !f->hw_frames_ctx || !f->data[0])
        return AVERROR(ENOSYS);
    AVHWFramesContext *frames = (void *)f->hw_frames_ctx->data;
    int ten = frames->sw_format == AV_PIX_FMT_P010;
    if (!ten && frames->sw_format != AV_PIX_FMT_NV12)
        return AVERROR(ENOSYS);
    int status = AVERROR_EXTERNAL;
    struct pl_frame src = {0};
    pl_frame_from_avframe(&src, f);
    src.rotation = d->held ? d->rotation : PL_ROTATION_0;
    for (int i = 0; i < 2; i++)
        src.planes[i].texture = NULL;
    pl_tex target = NULL;
    HANDLE handle = NULL;
    Slot *s = *slot;
    if (s && (s->width != o->width || s->height != o->height || s->hdr != hdr)) {
        video_slot_free(dev, s);
        s = *slot = NULL;
    }
    if (!s) {
        s = *slot = calloc(1, sizeof(*s));
        if (!s)
            return AVERROR(ENOMEM);
        s->width = o->width;
        s->height = o->height;
        s->hdr = hdr;
        D3D12_HEAP_PROPERTIES heap = {
            .Type = D3D12_HEAP_TYPE_DEFAULT, .CreationNodeMask = 1, .VisibleNodeMask = 1};
        D3D12_RESOURCE_DESC desc = {.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                                    .Width = o->width,
                                    .Height = o->height,
                                    .DepthOrArraySize = 1,
                                    .MipLevels = 1,
                                    .Format = hdr ? DXGI_FORMAT_R16G16B16A16_FLOAT
                                                  : DXGI_FORMAT_R8G8B8A8_UNORM,
                                    .SampleDesc = {1, 0},
                                    .Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET |
                                             D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS};
        if (FAILED(ID3D12Device_CreateCommittedResource(
                dev->host, &heap, D3D12_HEAP_FLAG_SHARED, &desc, D3D12_RESOURCE_STATE_COMMON, NULL,
                &IID_ID3D12Resource, (void **)&s->texture)) ||
            FAILED(ID3D12Device_CreateSharedHandle(dev->host, (ID3D12DeviceChild *)s->texture, NULL,
                                                   GENERIC_ALL, NULL, &handle)) ||
            FAILED(ID3D11Device5_OpenSharedResource1(dev->device, handle, &IID_ID3D11Texture2D,
                                                     (void **)&s->shared)))
            goto end;
    }
    target = pl_d3d11_wrap(dev->gpu, pl_d3d11_wrap_params(.tex = (ID3D11Resource *)s->shared));
    if (!target)
        goto end;
    for (int i = 0; i < 2; i++) {
        DXGI_FORMAT format = i ? (ten ? DXGI_FORMAT_R16G16_UNORM : DXGI_FORMAT_R8G8_UNORM)
                               : (ten ? DXGI_FORMAT_R16_UNORM : DXGI_FORMAT_R8_UNORM);
        src.planes[i].texture = pl_d3d11_wrap(
            dev->gpu,
            pl_d3d11_wrap_params(.tex = (ID3D11Resource *)f->data[0],
                                 .array_slice = (int)(intptr_t)f->data[1], .fmt = format,
                                 .w = (frames->width + i) >> i, .h = (frames->height + i) >> i));
        if (!src.planes[i].texture)
            goto end;
    }
    if (ten) {
        src.repr.bits.sample_depth = 16;
        src.repr.bits.bit_shift = 6;
    }
    int changed = 0;
    ASS_Image *images = subtitles(d, o, &changed, delay);
    if (!overlay(d, o, images, changed))
        goto end;
    struct pl_frame dst = {
        .num_planes = 1,
        .planes = {{.texture = target, .components = 4, .component_mapping = {0, 1, 2, 3}}},
        .repr = pl_color_repr_rgb,
        .color = hdr ? pl_color_space_hdr10 : pl_color_space_srgb,
        .overlays = d->overlays,
        .num_overlays = d->n_overlays};
    struct pl_render_params params = pl_render_default_params;
    params.info_callback = pass_time;
    params.info_priv = &o->pass_ns;
    if (!pl_render_image(d->rr, &src, &dst, &params))
        goto end;
    pl_gpu_flush(dev->gpu);
    ++dev->value;
    if (FAILED(ID3D11DeviceContext4_Signal(dev->ctx, dev->signal, dev->value)))
        goto end;
    ID3D11DeviceContext4_Flush(dev->ctx);
    if (FAILED(ID3D12CommandQueue_Wait(dev->queue, dev->fence, dev->value)))
        goto end;
    o->image = (uintptr_t)s->texture;
    status = 0;
end:
    if (handle)
        CloseHandle(handle);
    for (int i = 0; i < 2; i++)
        pl_tex_destroy(dev->gpu, &src.planes[i].texture);
    pl_tex_destroy(dev->gpu, &target);
    return status;
}
