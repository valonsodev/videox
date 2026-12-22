// The software path uses FFmpeg's zscale and tonemap filters in linear light.
// Rebuild on a representation change (e.g. HLS switching).
static int tone_map(Decoder *d, AVFrame **frame) {
    AVFrame *f = *frame;
    if (f->color_trc != AVCOL_TRC_SMPTE2084 && f->color_trc != AVCOL_TRC_ARIB_STD_B67)
        return 0;
    int key[] = {f->width,           f->height,     f->format,      f->color_trc,
                 f->color_primaries, f->colorspace, f->color_range, f->chroma_location};
    int ret;
    if (!d->graph || memcmp(key, d->tone_key, sizeof(key))) {
        avfilter_graph_free(&d->graph);
        AVFilterGraph *g = d->graph = avfilter_graph_alloc();
        if (!g)
            return AVERROR(ENOMEM);
        g->nb_threads = FFMAX(d->threads, 1);
        char options[256];
        snprintf(options, sizeof(options),
                 "video_size=%dx%d:pix_fmt=%d:time_base=1/1000000:pixel_aspect=1/1"
                 ":colorspace=%d:range=%d:chroma_location=%d",
                 f->width, f->height, f->format, f->colorspace, f->color_range, f->chroma_location);
        ret = avfilter_graph_create_filter(&d->input, avfilter_get_by_name("buffer"), "in", options,
                                           NULL, g);
        if (ret < 0)
            goto fail;
        AVFilterContext *prev = d->input;
        const char *names[] = {"zscale", "format", "tonemap", "zscale", "format", "buffersink"};
        const char *args[] = {
            "transfer=linear:npl=100",
            "pix_fmts=gbrpf32le",
            "tonemap=mobius:desat=2",
            "primaries=bt709:transfer=bt709:matrix=bt709:range=limited:dither=error_diffusion",
            "pix_fmts=yuv444p",
            NULL};
        for (unsigned i = 0; i < FF_ARRAY_ELEMS(names); i++) {
            const AVFilter *filter = avfilter_get_by_name(names[i]);
            if (!filter) {
                ret = AVERROR_FILTER_NOT_FOUND;
                goto fail;
            }
            AVFilterContext *next = NULL;
            ret = avfilter_graph_create_filter(&next, filter, NULL, args[i], NULL, g);
            if (ret < 0 || (ret = avfilter_link(prev, 0, next, 0)) < 0)
                goto fail;
            prev = next;
        }
        d->sink = prev;
        if ((ret = avfilter_graph_config(g, NULL)) < 0)
            goto fail;
        memcpy(d->tone_key, key, sizeof(key));
    }
    av_frame_unref(d->mapped);
    ret = av_buffersrc_add_frame_flags(d->input, f, AV_BUFFERSRC_FLAG_KEEP_REF);
    if (ret < 0 || (ret = av_buffersink_get_frame(d->sink, d->mapped)) < 0)
        goto fail;
    *frame = d->mapped;
    return 0;
fail:
    avfilter_graph_free(&d->graph);
    return ret;
}
