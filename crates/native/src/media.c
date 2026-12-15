#ifdef VIDEO_D3D
#define COBJMACROS
#endif
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <limits.h>
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/pixdesc.h>
#include <libavutil/imgutils.h>
#include <libavutil/display.h>
#include <libavutil/time.h>
#include <libswscale/swscale.h>
#include <libavfilter/avfilter.h>
#include <libavfilter/buffersink.h>
#include <libavfilter/buffersrc.h>
#include <libswresample/swresample.h>
#include <ass/ass.h>
#if defined(VIDEO_VK)
#include "gpu.h"
#define VIDEO_FMT AV_PIX_FMT_VULKAN
#elif defined(VIDEO_D3D)
#include "d3d.h"
#define VIDEO_FMT AV_PIX_FMT_D3D11
#else
#include "metal.h"
#define VIDEO_FMT AV_PIX_FMT_VIDEOTOOLBOX
#endif

// FFmpeg returns absolute microseconds. Rust owns the presentation timeline.
typedef int (*VideoAbortCb)(const void *ctx);
typedef struct {
    AVFormatContext *fmt;
    VideoAbortCb is_aborted;
    const void *abort_ctx;
} Source;
typedef struct {
    int id, type, width, height, depth, primaries, transfer, matrix, range;
    int sar_num, sar_den;
    double rotation;
    int64_t start, duration, bitrate;
    const char *name, *language, *title, *variant_bitrate;
} Info;
typedef struct {
    int stream, size, key;
    int64_t duration, pts, pos;
} PacketMeta;

static double stream_rotation(const AVStream *st) {
    const AVPacketSideData *sd = av_packet_side_data_get(
        st->codecpar->coded_side_data, st->codecpar->nb_coded_side_data,
        AV_PKT_DATA_DISPLAYMATRIX);
    if (!sd || sd->size < 9 * (int)sizeof(int32_t))
        return 0;
    return av_display_rotation_get((const int32_t *)sd->data);
}

static const char *tag(AVDictionary *dict, const char *key) {
    AVDictionaryEntry *e = av_dict_get(dict, key, NULL, 0);
    return e ? e->value : "";
}
static int interrupted(void *ctx) {
    Source *src = (Source *)ctx;
    return src->is_aborted ? src->is_aborted(src->abort_ctx) : 0;
}
Source *video_alloc(VideoAbortCb is_aborted, const void *abort_ctx) {
    Source *src = calloc(1, sizeof(Source));
    if (src) {
        src->is_aborted = is_aborted;
        src->abort_ctx = abort_ctx;
    }
    return src;
}
void video_close(Source *src) {
    if (!src)
        return;
    avformat_close_input(&src->fmt);
    free(src);
}
int video_open(Source *src, const char *url, const char *headers, int64_t *origin) {
    src->fmt = avformat_alloc_context();
    if (!src->fmt)
        return AVERROR(ENOMEM);
    src->fmt->interrupt_callback = (AVIOInterruptCB){interrupted, src};
    AVDictionary *opts = NULL;
    av_dict_set(&opts, "rw_timeout", "10000000", 0);
    if (!strncmp(url, "https://", 8) || !strncmp(url, "http://", 7)) {
        av_dict_set(&opts, "protocol_whitelist", "http,https,tcp,tls,crypto,httpproxy", 0);
        av_dict_set(&opts, "tls_verify", "1", 0);
        av_dict_set(&opts, "reconnect", "1", 0);
        av_dict_set(&opts, "reconnect_streamed", "1", 0);
        av_dict_set(&opts, "reconnect_delay_max", "4", 0);
        if (headers && *headers)
            av_dict_set(&opts, "headers", headers, 0);
    }
    int ret = avformat_open_input(&src->fmt, url, NULL, &opts);
    av_dict_free(&opts);
    if (ret < 0)
        return ret;
    if ((ret = avformat_find_stream_info(src->fmt, NULL)) < 0)
        return ret;
    *origin = src->fmt->start_time;
    return 0;
}
int video_info(Source *s, int i, Info *out) {
    AVFormatContext *f = s->fmt;
    if (i < 0) {
        int can_seek = f->pb && (f->pb->seekable & (AVIO_SEEKABLE_NORMAL | AVIO_SEEKABLE_TIME));
        *out = (Info){.duration = f->duration,
                      .name = f->iformat->name,
                      .title = tag(f->metadata, "title"),
                      .bitrate = f->bit_rate,
                      .id = can_seek};
    } else if ((unsigned)i < f->nb_streams) {
        AVStream *st = f->streams[i];
        AVCodecParameters *p = st->codecpar;
        const AVPixFmtDescriptor *pix =
            p->codec_type == AVMEDIA_TYPE_VIDEO ? av_pix_fmt_desc_get(p->format) : NULL;
        AVRational sar = p->codec_type == AVMEDIA_TYPE_VIDEO
                             ? av_guess_sample_aspect_ratio(f, st, NULL)
                             : (AVRational){0, 1};
        double rot = p->codec_type == AVMEDIA_TYPE_VIDEO ? stream_rotation(st) : 0;
        *out = (Info){.id = i,
                      .type = p->codec_type,
                      .width = p->width,
                      .height = p->height,
                      .sar_num = sar.num,
                      .sar_den = sar.den,
                      .rotation = rot,
                      .name = avcodec_get_name(p->codec_id),
                      .title = tag(st->metadata, "title"),
                      .language = tag(st->metadata, "language"),
                      .variant_bitrate = tag(st->metadata, "variant_bitrate"),
                      .depth = pix ? pix->comp[0].depth : 0,
                      .primaries = p->color_primaries,
                      .transfer = p->color_trc,
                      .matrix = p->color_space,
                      .range = p->color_range};
        if (st->disposition & AV_DISPOSITION_ATTACHED_PIC)
            out->type = 4;
    } else if ((unsigned)i - f->nb_streams < f->nb_chapters) {
        AVChapter *c = f->chapters[i - f->nb_streams];
        *out = (Info){.type = 100,
                      .title = tag(c->metadata, "title"),
                      .start = av_rescale_q(c->start, c->time_base, AV_TIME_BASE_Q),
                      .duration = av_rescale_q(av_sat_sub64(c->end, c->start), c->time_base, AV_TIME_BASE_Q)};
    } else
        return 0;
    return 1;
}
void video_select(Source *s, int v, int a, int sub) {
    for (unsigned i = 0; i < s->fmt->nb_streams; i++)
        s->fmt->streams[i]->discard =
            ((int)i == v || (int)i == a || (int)i == sub) ? AVDISCARD_DEFAULT : AVDISCARD_ALL;
}
void video_enable(Source *s, int stream) {
    if ((unsigned)stream < s->fmt->nb_streams)
        s->fmt->streams[stream]->discard = AVDISCARD_DEFAULT;
}
void video_reset_io(Source *s) {
    if (s->fmt && s->fmt->pb) {
        s->fmt->pb->eof_reached = 0;
        s->fmt->pb->error = 0;
    }
}
int video_seek(Source *s, int64_t target) {
    if (interrupted(s))
        return AVERROR_EXIT;
    video_reset_io(s);
    return avformat_seek_file(s->fmt, -1, INT64_MIN, target, target, AVSEEK_FLAG_BACKWARD);
}
int video_read_packet(Source *s, AVPacket *pkt, PacketMeta *meta) {
    int ret = av_read_frame(s->fmt, pkt);
    if (ret < 0)
        return ret == AVERROR_EOF ? 0 : ret;
    AVRational time = s->fmt->streams[pkt->stream_index]->time_base;
    *meta = (PacketMeta){
        .stream = pkt->stream_index,
        .size = pkt->size,
        .key = !!(pkt->flags & AV_PKT_FLAG_KEY),
        .duration = av_rescale_q(pkt->duration, time, AV_TIME_BASE_Q),
        .pts = pkt->pts == AV_NOPTS_VALUE
                   ? AV_NOPTS_VALUE
                   : av_rescale_q(pkt->pts, time, AV_TIME_BASE_Q),
        .pos = pkt->pos,
    };
    return 1;
}

typedef struct {
    int width, height, hardware;
    int64_t pts, duration;
    uint64_t image, sem, value, pass_ns, mask_bytes, upload_bytes, download_bytes;
    int decoder, depth, primaries, transfer, matrix, range;
} Output;
#include "bitmap.h"
typedef struct {
    Device *device;
    AVCodecContext *codec, *subtitle;
    AVRational time, sub_time;
    int64_t preroll_pos;
    AVFrame *frame, *download, *mapped, *held;
    AVFilterGraph *graph;
    AVBufferRef *interop;
    AVFilterContext *input, *sink;
    int tone_key[8];
    struct SwsContext *sws;
    SwrContext *swr;
    AVChannelLayout swr_layout;
    int swr_format, swr_rate;
    int rate, channels;
    ASS_Library *library;
    ASS_Renderer *renderer;
    ASS_Track *track;
    Bitmap *bitmaps;
    int visible, sub_width, sub_height, rotation;
    // The text track's own style values, kept so a restyle can be undone.
    ASS_Style *sub_base;
    int sub_base_n;
    // Where libass drew text last, in output pixels, and the output's size then.
    int sub_box[4], sub_box_valid, sub_box_w, sub_box_h;
#ifdef VIDEO_PL
    pl_renderer rr;
    pl_tex planes[4];
    struct pl_overlay *overlays;
    int n_overlays;
    bool overlay_dirty;
#endif
} Decoder;

#ifdef VIDEO_PL
static void clear_overlays(Decoder *dec) {
    for (int i = 0; i < dec->n_overlays; i++) {
        struct pl_overlay *o = &dec->overlays[i];
        pl_tex_destroy(dec->device->gpu, &o->tex);
        free((void *)o->parts);
    }
    free(dec->overlays);
    dec->overlays = NULL;
    dec->n_overlays = 0;
}
// pl_d3d11 is not thread safe and shares the immediate context with FFmpeg and
// every other decoder on the device.
static void device_lock(Device *dev, bool on) {
#ifdef VIDEO_D3D
    AVD3D11VADeviceContext *ctx = ((AVHWDeviceContext *)dev->hw->data)->hwctx;
    (on ? ctx->lock : ctx->unlock)(ctx->lock_ctx);
#else
    (void)dev;
    (void)on;
#endif
}
#endif
#ifdef VIDEO_VK
#include "interop.h"
#endif
static enum AVPixelFormat choose_format(AVCodecContext *c, const enum AVPixelFormat *fmt) {
    enum AVPixelFormat preferred = VIDEO_FMT;
    AVHWDeviceContext *dev = (void *)c->hw_device_ctx->data;
    if (dev->type == AV_HWDEVICE_TYPE_CUDA)
        preferred = AV_PIX_FMT_CUDA;
    if (dev->type == AV_HWDEVICE_TYPE_VAAPI)
        preferred = AV_PIX_FMT_VAAPI;
    for (int i = 0; fmt[i] != AV_PIX_FMT_NONE; i++)
        if (fmt[i] == preferred)
            return fmt[i];
    for (; *fmt != AV_PIX_FMT_NONE; fmt++)
        if (!(av_pix_fmt_desc_get(*fmt)->flags & AV_PIX_FMT_FLAG_HWACCEL))
            return *fmt;
    return AV_PIX_FMT_NONE;
}
static bool supports_hw_device(const AVCodec *codec, enum AVHWDeviceType hw_type) {
    for (int i = 0;; i++) {
        const AVCodecHWConfig *cfg = avcodec_get_hw_config(codec, i);
        if (!cfg)
            return false;
        if ((cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) &&
            cfg->device_type == hw_type)
            return true;
    }
}
static const AVCodec *find_hw_decoder(enum AVCodecID id, enum AVHWDeviceType hw_type) {
    const AVCodec *codec = avcodec_find_decoder(id);
    if (codec && supports_hw_device(codec, hw_type))
        return codec;
    void *iter = NULL;
    const AVCodec *candidate;
    while ((candidate = av_codec_iterate(&iter))) {
        if (candidate->id == id && av_codec_is_decoder(candidate) &&
            !(candidate->capabilities & AV_CODEC_CAP_AVOID_PROBING) &&
            supports_hw_device(candidate, hw_type))
            return candidate;
    }
    return codec;
}
typedef struct {
    int backend, ordinal, rotation, threads, thumbnail;
} DecodeConfig;

static AVCodecContext *open_codec(AVStream *st, Device *d, const DecodeConfig *config) {
    AVBufferRef *hw_ctx = NULL;
    const AVCodec *codec = NULL;
    if (d) {
#ifdef VIDEO_VK
        hw_ctx = decoder_device(d, config->backend, config->ordinal);
#else
        hw_ctx = av_buffer_ref(d->hw);
#endif
        if (!hw_ctx)
            return NULL;
        AVHWDeviceContext *hw = (void *)hw_ctx->data;
        codec = find_hw_decoder(st->codecpar->codec_id, hw->type);
    } else {
        codec = avcodec_find_decoder(st->codecpar->codec_id);
    }
    if (!codec) {
        av_buffer_unref(&hw_ctx);
        return NULL;
    }
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c || avcodec_parameters_to_context(c, st->codecpar) < 0)
        goto fail;
    c->pkt_timebase = st->time_base;
    c->thread_count = config->threads;
    if (config->thumbnail && !hw_ctx)
        c->thread_type = FF_THREAD_SLICE;
    if (hw_ctx) {
        c->hw_device_ctx = hw_ctx;
        hw_ctx = NULL;
#ifdef VIDEO_PL
        if (c->codec_id == AV_CODEC_ID_AV1)
            c->export_side_data |= AV_CODEC_EXPORT_DATA_FILM_GRAIN;
#endif
        c->get_format = choose_format;
        c->thread_count = 1;
        c->extra_hw_frames = 6;
    }
    if (avcodec_open2(c, codec, NULL) < 0)
        goto fail;
    return c;
fail:
    av_buffer_unref(&hw_ctx);
    avcodec_free_context(&c);
    return NULL;
}

void video_decoder_flush(Decoder *d, int flush_subs) {
    if (!d)
        return;
    if (d->codec)
        avcodec_flush_buffers(d->codec);
    if (d->subtitle)
        avcodec_flush_buffers(d->subtitle);
    av_frame_unref(d->frame);
    if (d->held)
        av_frame_unref(d->held);
    av_frame_unref(d->download);
    av_frame_unref(d->mapped);
    d->preroll_pos = 0;
    if (flush_subs) {
        while (d->bitmaps)
            discard_bitmap(&d->bitmaps);
        d->visible = 0;
        if (d->track)
            ass_flush_events(d->track);
#ifdef VIDEO_PL
        d->overlay_dirty = true;
#endif
    }
    if (d->swr) {
        swr_free(&d->swr);
        av_channel_layout_uninit(&d->swr_layout);
        d->swr_format = 0;
        d->swr_rate = 0;
    }
}
static char *copy_str(const char *s) {
    size_t n = strlen(s) + 1;
    char *c = malloc(n);
    if (c)
        memcpy(c, s, n);
    return c;
}

static void free_sub_base(Decoder *d) {
    for (int i = 0; i < d->sub_base_n; i++)
        free(d->sub_base[i].FontName);
    free(d->sub_base);
    d->sub_base = NULL;
    d->sub_base_n = 0;
}

typedef struct {
    double scale;                  // font size, 1 for the track's own
    uint32_t text, outline, back;  // 0xRRGGBBAA, AA the opacity
    int edge;                      // 0 none, 1 outline, 2 drop shadow
    double bottom;                 // bottom margin as a fraction of the height, < 0 for the track's own
    const char *font;              // NULL or empty for the track's own
    int enabled;                   // 0 restores the track's own style
    double edge_width;             // outline width or shadow depth, as a fraction of the height
    int bold;
    int align;                     // 0 left, 1 centre, 2 right
    double center;                 // centre of each line across the width, as a fraction; < 0 to align instead
} SubStyle;

// Where libass last drew text, as fractions of the output's width and height. Returns 0 when no
// text was on the last picture.
int video_sub_bounds(Decoder *d, double *out) {
    if (!d || !d->sub_box_valid || d->sub_box_w <= 0 || d->sub_box_h <= 0)
        return 0;
    out[0] = (double)d->sub_box[0] / d->sub_box_w;
    out[1] = (double)d->sub_box[1] / d->sub_box_h;
    out[2] = (double)d->sub_box[2] / d->sub_box_w;
    out[3] = (double)d->sub_box[3] / d->sub_box_h;
    return 1;
}

static uint32_t ass_color(uint32_t rgba) { return (rgba & 0xFFFFFF00u) | (255 - (rgba & 0xFF)); }

// Restyles text subtitles (SRT, WebVTT and the like, which FFmpeg turns into a
// plain ASS style). ASS and SSA tracks keep their author's styles, and
// picture subtitles are unchanged. Returns 1 when the track was restyled.
int video_sub_style(Decoder *d, const SubStyle *st) {
    if (!d || !d->track || !d->subtitle)
        return 0;
    enum AVCodecID id = d->subtitle->codec_id;
    if (id == AV_CODEC_ID_ASS || id == AV_CODEC_ID_SSA ||
        (d->subtitle->codec_descriptor && !(d->subtitle->codec_descriptor->props & AV_CODEC_PROP_TEXT_SUB)))
        return 0;
    ASS_Track *t = d->track;
    if (!d->sub_base && t->n_styles > 0) {
        d->sub_base = calloc(t->n_styles, sizeof(ASS_Style));
        if (!d->sub_base)
            return 0;
        for (int i = 0; i < t->n_styles; i++) {
            d->sub_base[i] = t->styles[i];
            d->sub_base[i].Name = NULL;
            d->sub_base[i].FontName = copy_str(t->styles[i].FontName ? t->styles[i].FontName : "");
        }
        d->sub_base_n = t->n_styles;
    }
    int play_y = t->PlayResY > 0 ? t->PlayResY : 288;
    for (int i = 0; i < t->n_styles && i < d->sub_base_n; i++) {
        ASS_Style *s = &t->styles[i];
        const ASS_Style *b = &d->sub_base[i];
        const char *font = st->enabled && st->font && *st->font ? st->font : b->FontName;
        char *name = copy_str(font ? font : "");
        if (name) {
            free(s->FontName);
            s->FontName = name;
        }
        if (!st->enabled) {
            s->FontSize = b->FontSize;
            s->PrimaryColour = b->PrimaryColour;
            s->OutlineColour = b->OutlineColour;
            s->BackColour = b->BackColour;
            s->BorderStyle = b->BorderStyle;
            s->Outline = b->Outline;
            s->Shadow = b->Shadow;
            s->MarginV = b->MarginV;
            s->Bold = b->Bold;
            s->Alignment = b->Alignment;
            s->MarginL = b->MarginL;
            s->MarginR = b->MarginR;
            continue;
        }
        s->FontSize = b->FontSize * (st->scale > 0 ? st->scale : 1);
        s->PrimaryColour = ass_color(st->text);
        s->OutlineColour = ass_color(st->outline);
        s->BackColour = ass_color(st->back);
        int boxed = (st->back & 0xFF) != 0;
        // Style 4 draws a box in BackColour behind the text and keeps its outline.
        s->BorderStyle = boxed ? 4 : 1;
        double edge = play_y * st->edge_width;
        // In a box the outline width pads the box, so keep some even without an outline.
        s->Outline = st->edge == 1 ? edge : boxed ? (edge > 0 ? edge : play_y * 0.004) : 0;
        if (boxed && st->edge != 1)
            s->OutlineColour = s->BackColour;
        s->Shadow = st->edge == 2 && !boxed ? edge : 0;
        if (st->edge == 2 && !boxed)
            s->BackColour = ass_color(st->outline);
        s->Bold = st->bold ? -1 : 0;
        // libass's own alignment flags: HALIGN 1, 2 and 3 are left, centre and right along the
        // bottom (VALIGN_SUB is 0).
        s->Alignment = 1 + (st->align < 0 ? 1 : st->align > 2 ? 2 : st->align);
        s->MarginL = b->MarginL;
        s->MarginR = b->MarginR;
        if (st->center >= 0) {
            // Plain styles have no free x position, but a centred line sits midway between the
            // margins, so uneven margins put its centre anywhere.
            int play_x = t->PlayResX > 0 ? t->PlayResX : 384;
            double c = (st->center > 1 ? 1 : st->center) * play_x;
            s->Alignment = 2;
            s->MarginL = c > play_x / 2.0 ? (int)(2 * c - play_x + 0.5) : 0;
            s->MarginR = c < play_x / 2.0 ? (int)(play_x - 2 * c + 0.5) : 0;
        }
        s->MarginV = st->bottom >= 0 ? (int)(play_y * st->bottom + 0.5) : b->MarginV;
        if (st->bottom > 0.5) {
            // In the top half the text hangs from its top edge, where one line would start, so
            // more lines grow down into the picture rather than up out of it.
            // libass keeps alignment as flags, not ASS numpad digits: 4 is VALIGN_TOP.
            s->Alignment |= 4;
            double top = play_y * (1 - st->bottom) - s->FontSize;
            s->MarginV = top > 0 ? (int)(top + 0.5) : 0;
        }
    }
#ifdef VIDEO_PL
    d->overlay_dirty = true;
#endif
    return 1;
}

void video_decoder_free(Decoder *d) {
    if (!d)
        return;
#ifdef VIDEO_PL
    if (d->device) {
        device_lock(d->device, true);
        clear_overlays(d);
        pl_renderer_destroy(&d->rr);
        for (int i = 0; i < 4; i++)
            pl_tex_destroy(d->device->gpu, &d->planes[i]);
        device_lock(d->device, false);
    }
#endif
    while (d->bitmaps)
        discard_bitmap(&d->bitmaps);
    avfilter_graph_free(&d->graph);
    av_frame_free(&d->mapped);
    av_buffer_unref(&d->interop);
    av_frame_free(&d->download);
    av_frame_free(&d->frame);
    av_frame_free(&d->held);
    avcodec_free_context(&d->codec);
    avcodec_free_context(&d->subtitle);
    swr_free(&d->swr);
    av_channel_layout_uninit(&d->swr_layout);
    sws_freeContext(d->sws);
    free_sub_base(d);
    if (d->track)
        ass_free_track(d->track);
    if (d->renderer)
        ass_renderer_done(d->renderer);
    if (d->library)
        ass_library_done(d->library);
    free(d);
}
Decoder *video_decoder(Source *s, int stream, int sub, Device *device, int rate, int channels,
                       Source *sidecar, const DecodeConfig *config, int *hw_failed) {
    Source *subs = sidecar ? sidecar : s;
    if ((unsigned)stream >= s->fmt->nb_streams ||
        (sub >= 0 && (unsigned)sub >= subs->fmt->nb_streams))
        return NULL;
    Decoder *d = calloc(1, sizeof(*d));
    if (!d)
        return NULL;
    AVStream *st = s->fmt->streams[stream];
    if (config->thumbnail && !(d->held = av_frame_alloc()))
        goto fail;
    d->codec = open_codec(st, config->backend ? device : NULL, config);
    if (!d->codec) {
        *hw_failed = !!config->backend;
        goto fail;
    }
    d->frame = av_frame_alloc();
    d->download = av_frame_alloc();
    d->mapped = av_frame_alloc();
    if (!d->frame || !d->download || !d->mapped)
        goto fail;
    d->rate = rate;
    d->channels = channels;
    d->time = st->time_base;
    d->device = device;
    d->rotation = config->rotation;
#ifdef VIDEO_PL
    if (device) {
        device_lock(device, true);
        d->rr = pl_renderer_create(device->log, device->gpu);
        device_lock(device, false);
        if (!d->rr)
            goto fail;
    }
#endif
    if (sub >= 0) {
        AVStream *subtitle = subs->fmt->streams[sub];
        d->sub_time = subtitle->time_base;
        d->subtitle = open_codec(subtitle, NULL, &(DecodeConfig){.threads = 1});
        if (!d->subtitle)
            goto fail;
        d->library = ass_library_init();
        if (!d->library)
            goto fail;
        for (unsigned i = 0; i < s->fmt->nb_streams; i++) {
            AVStream *a = s->fmt->streams[i];
            AVCodecParameters *p = a->codecpar;
            if (p->codec_type == AVMEDIA_TYPE_ATTACHMENT &&
                (p->codec_id == AV_CODEC_ID_TTF || p->codec_id == AV_CODEC_ID_OTF) &&
                p->extradata_size > 0)
                ass_add_font(d->library, tag(a->metadata, "filename"), (char *)p->extradata,
                             p->extradata_size);
        }
        d->renderer = ass_renderer_init(d->library);
        d->track = ass_new_track(d->library);
        if (!d->renderer || !d->track)
            goto fail;
        ass_set_fonts(d->renderer, NULL, "sans-serif", ASS_FONTPROVIDER_AUTODETECT, NULL, 1);
        if (d->subtitle->subtitle_header)
            ass_process_codec_private(d->track, (char *)d->subtitle->subtitle_header,
                                      d->subtitle->subtitle_header_size);
    }
    return d;
fail:
    video_decoder_free(d);
    return NULL;
}
// Thumbnail lookahead only swaps frame headers. The decoder owns both pictures.
void video_swap_picture(Decoder *d) {
    AVFrame *tmp = d->held;
    d->held = d->frame;
    d->frame = tmp;
}

typedef struct {
    int64_t origin, next;
    int64_t (*timestamp)(int64_t, int64_t, int64_t, int64_t);
    PaletteRow palette;
} SubtitleOps;
int video_send(Decoder *d, const AVPacket *pkt) { return avcodec_send_packet(d->codec, pkt); }
void video_sub(Decoder *d, const AVPacket *pkt, const SubtitleOps *ops) {
    if (!d->subtitle || (d->preroll_pos > 0 && pkt->pos >= 0 && pkt->pos <= d->preroll_pos))
        return;
    AVSubtitle sub = {0};
    int got = 0;
    if (avcodec_decode_subtitle2(d->subtitle, &sub, &got, pkt) >= 0 && got) {
        int64_t packet = pkt->pts == AV_NOPTS_VALUE ? AV_NOPTS_VALUE
                         : av_rescale_q(pkt->pts, d->sub_time, AV_TIME_BASE_Q);
        int64_t pts = ops->timestamp(sub.pts, packet, ops->origin, ops->next);
        if (!sub.num_rects || sub.rects[0]->type == SUBTITLE_BITMAP)
            bitmap_packet(&d->bitmaps, &sub, pts, ops->palette);
        for (unsigned i = 0; i < sub.num_rects; i++) {
            char *line = sub.rects[i]->ass;
            if (line)
                ass_process_chunk(d->track, line, strlen(line), pts / 1000 + sub.start_display_time,
                                  sub.end_display_time - sub.start_display_time);
        }
    }
    avsubtitle_free(&sub);
}
// Seeking to a video keyframe can skip subtitle packets whose cues remain
// visible. Scan a bounded local window, decoding only the selected subtitles.
// Matroska packets have physical file positions, so replayed packets can be
// skipped without conflating different dialogue lines sharing a timestamp.
void video_preroll(Source *s, Decoder *d, int sub, int64_t start, int64_t stop,
                   const SubtitleOps *ops) {
    AVFormatContext *fmt = s->fmt;
    if (!d->subtitle || (unsigned)sub >= fmt->nb_streams || !fmt->url ||
        !strstr(fmt->iformat->name, "matroska"))
        return;
    const char *protocol = avio_find_protocol_name(fmt->url);
    if (!protocol || strcmp(protocol, "file") || video_seek(s, start) < 0)
        return;

    AVPacket *pkt = av_packet_alloc();
    if (!pkt)
        return;
    int64_t last = 0;
    int64_t budget = 64 * 1024 * 1024;
    for (int i = 0; i < 8192 && budget > 0 && !interrupted(s); i++) {
        if (av_read_frame(fmt, pkt) < 0)
            break;
        budget -= pkt->size;
        AVStream *stream = fmt->streams[pkt->stream_index];
        int64_t ts = pkt->dts == AV_NOPTS_VALUE ? pkt->pts : pkt->dts;
        if (ts != AV_NOPTS_VALUE && av_compare_ts(ts, stream->time_base, stop, AV_TIME_BASE_Q) > 0)
            break;
        if (pkt->stream_index == sub && pkt->pos > 0) {
            video_sub(d, pkt, ops);
            last = FFMAX(last, pkt->pos);
        }
        av_packet_unref(pkt);
    }
    av_packet_free(&pkt);
    d->preroll_pos = last;
}

int video_receive(Decoder *d, Output *o) {
    AVFrame *f = d->frame;
    int ret = avcodec_receive_frame(d->codec, f);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF)
        return 0;
    if (ret < 0)
        return ret;
    o->pts = f->best_effort_timestamp == AV_NOPTS_VALUE
                 ? AV_NOPTS_VALUE
                 : av_rescale_q(f->best_effort_timestamp, d->time, AV_TIME_BASE_Q);
    o->duration = av_rescale_q(f->duration, d->time, AV_TIME_BASE_Q);
    o->width = f->width;
    o->height = f->height;
    o->hardware = !!f->hw_frames_ctx;
    if (f->width > 0) {
        enum AVPixelFormat format = f->format;
        if (f->hw_frames_ctx) {
            AVHWFramesContext *hw = (void *)f->hw_frames_ctx->data;
            format = hw->sw_format;
            switch (hw->device_ctx->type) {
            case AV_HWDEVICE_TYPE_VULKAN:
                o->decoder = 1;
                break;
            case AV_HWDEVICE_TYPE_CUDA:
                o->decoder = 2;
                break;
            case AV_HWDEVICE_TYPE_VAAPI:
                o->decoder = 3;
                break;
            case AV_HWDEVICE_TYPE_D3D11VA:
                o->decoder = 4;
                break;
            case AV_HWDEVICE_TYPE_VIDEOTOOLBOX:
                o->decoder = 5;
                break;
            default:
                break;
            }
        }
        const AVPixFmtDescriptor *pix = av_pix_fmt_desc_get(format);
        o->depth = pix ? pix->comp[0].depth : 0;
        o->primaries = f->color_primaries;
        o->transfer = f->color_trc;
        o->matrix = f->colorspace;
        o->range = f->color_range;
    }
    return 1;
}
int video_audio_size(Decoder *d, int64_t *delay) {
    AVFrame *f = d->frame;
    if (!av_channel_layout_check(&f->ch_layout) || f->sample_rate <= 0)
        return AVERROR_INVALIDDATA;
    if (!d->swr || d->swr_format != f->format || d->swr_rate != f->sample_rate ||
        av_channel_layout_compare(&d->swr_layout, &f->ch_layout) != 0) {
        // Install the new converter only after all initialization succeeds.
        // The old filter delay belongs to the previous input timeline.
        AVChannelLayout in = {0}, out = {0};
        SwrContext *next = NULL;
        int ret = av_channel_layout_copy(&in, &f->ch_layout);
        if (ret < 0)
            return ret;
        av_channel_layout_default(&out, d->channels);
        ret = swr_alloc_set_opts2(&next, &out, AV_SAMPLE_FMT_FLT, d->rate, &in, f->format,
                                  f->sample_rate, 0, NULL);
        av_channel_layout_uninit(&out);
        if (ret < 0 || (ret = swr_init(next)) < 0) {
            av_channel_layout_uninit(&in);
            swr_free(&next);
            return ret;
        }
        swr_free(&d->swr);
        av_channel_layout_uninit(&d->swr_layout);
        d->swr = next;
        d->swr_layout = in;
        d->swr_rate = f->sample_rate;
        d->swr_format = f->format;
    }
    int n = swr_get_out_samples(d->swr, f->nb_samples);
    if (n < 0)
        return n;
    if (n > INT_MAX / d->channels)
        return AVERROR(EOVERFLOW);
    *delay = av_rescale(swr_get_delay(d->swr, f->sample_rate), 1000000, f->sample_rate);
    return n * d->channels;
}

int video_audio(Decoder *d, float *samples, int capacity) {
    AVFrame *f = d->frame;
    uint8_t *dst = (uint8_t *)samples;
    int count = swr_convert(d->swr, &dst, capacity / d->channels,
                            (const uint8_t **)f->extended_data, f->nb_samples);
    return count < 0 ? count : count * d->channels;
}

static ASS_Image *subtitles(Decoder *d, Output *o, int *changed, int64_t now) {
    if (!d->renderer)
        return NULL;
    ass_set_frame_size(d->renderer, o->width, o->height);
    ass_set_storage_size(d->renderer, d->frame->width, d->frame->height);
    ASS_Image *images = ass_render_frame(d->renderer, d->track, now / 1000, changed);
    int x0 = INT_MAX, y0 = INT_MAX, x1 = INT_MIN, y1 = INT_MIN;
    for (ASS_Image *m = images; m; m = m->next) {
        if (m->w <= 0 || m->h <= 0)
            continue;
        x0 = m->dst_x < x0 ? m->dst_x : x0;
        y0 = m->dst_y < y0 ? m->dst_y : y0;
        x1 = m->dst_x + m->w > x1 ? m->dst_x + m->w : x1;
        y1 = m->dst_y + m->h > y1 ? m->dst_y + m->h : y1;
    }
    d->sub_box_valid = x1 > x0 && y1 > y0;
    if (d->sub_box_valid) {
        d->sub_box[0] = x0;
        d->sub_box[1] = y0;
        d->sub_box[2] = x1 - x0;
        d->sub_box[3] = y1 - y0;
        d->sub_box_w = o->width;
        d->sub_box_h = o->height;
    }
    if (o->width != d->sub_width || o->height != d->sub_height) {
        *changed = 2;
        d->sub_width = o->width;
        d->sub_height = o->height;
    }
    while (d->bitmaps && d->bitmaps->end <= now) {
        discard_bitmap(&d->bitmaps);
        *changed = 2;
    }
    int visible = 0;
    for (Bitmap *b = d->bitmaps; b && b->start <= now; b = b->next)
        visible++;
    if (visible != d->visible)
        *changed = 2;
    d->visible = visible;
    return images;
}

// A cursor borrows the decoder's current libass and bitmap layers. No decoder
// mutation is allowed until Rust has consumed the rows.
typedef struct {
    ASS_Image *mask;
    Bitmap *bitmap;
    int remaining;
} LayerCursor;
typedef struct {
    const uint8_t *data;
    int x, y, width, height, stride;
    uint32_t color;
    int rgba;
} Layer;

void video_layers(Decoder *d, Output *o, int64_t now, LayerCursor *cursor) {
#ifdef VIDEO_PL
    // CPU rendering consumes libass's change flag. Force a refresh on return to GPU.
    d->overlay_dirty = true;
#endif
    int changed = 0;
    cursor->mask = subtitles(d, o, &changed, now);
    cursor->bitmap = d->bitmaps;
    cursor->remaining = d->visible;
}

int video_next_layer(LayerCursor *cursor, Layer *layer) {
    if (cursor->mask) {
        ASS_Image *m = cursor->mask;
        cursor->mask = m->next;
        *layer = (Layer){m->bitmap, m->dst_x, m->dst_y, m->w, m->h, m->stride, m->color, 0};
        return 1;
    }
    if (cursor->remaining > 0 && cursor->bitmap) {
        Bitmap *b = cursor->bitmap;
        cursor->bitmap = b->next;
        cursor->remaining--;
        *layer = (Layer){b->rgba, b->x, b->y, b->w, b->h, 4 * b->w, 0, 1};
        return 1;
    }
    return 0;
}

#ifdef VIDEO_PL
// Keep existing mask textures across animation frames. pl_tex_recreate
// reuses a compatible allocation. On any failure release the complete set
// and force a retry even if libass reports no change on the next frame.
static bool upload_overlays(Decoder *d, Output *o, ASS_Image *img, bool positions_only) {
    pl_gpu gpu = d->device->gpu;
    int count = d->visible;
    for (ASS_Image *m = img; m; m = m->next)
        if (m->w && m->h)
            count++;
    if (count != d->n_overlays) {
        positions_only = false;
        clear_overlays(d);
        if (!count)
            return true;
        d->overlays = calloc(count, sizeof(*d->overlays));
        if (!d->overlays)
            return false;
        d->n_overlays = count;
    }
    Bitmap *b = d->bitmaps;
    for (int i = 0; i < count; i++) {
        while (img && (!img->w || !img->h))
            img = img->next;
        const int w = img ? img->w : b->w, h = img ? img->h : b->h;
        const int x = img ? img->dst_x : b->x, y = img ? img->dst_y : b->y;
        struct pl_overlay *layer = &d->overlays[i];
        struct pl_overlay_part *p = (struct pl_overlay_part *)layer->parts;
        if (!p)
            p = calloc(1, sizeof(*p));
        if (!p)
            return false;
        layer->parts = p;
        layer->num_parts = 1;
        layer->mode = img ? PL_OVERLAY_MONOCHROME : PL_OVERLAY_NORMAL;
        layer->repr = pl_color_repr_rgb;
        layer->repr.alpha = PL_ALPHA_INDEPENDENT;
        layer->color = pl_color_space_srgb;
        p->src = (pl_rect2df){0, 0, w, h};
        p->dst = (pl_rect2df){x, y, (float)x + w, (float)y + h};
        if (!img) {
            float sx = (float)o->width / d->frame->width, sy = (float)o->height / d->frame->height;
            p->dst = (pl_rect2df){x * sx, y * sy, ((float)x + w) * sx, ((float)y + h) * sy};
        }
        if (img) {
            for (int c = 0; c < 3; c++)
                p->color[c] = ((img->color >> (24 - 8 * c)) & 255) / 255.f;
            p->color[3] = (255 - (img->color & 255)) / 255.f;
        }
        // libass change code 1 preserves mask contents. Bitmap changes,
        // resizes and invalidated overlays always force a full upload.
        if (!positions_only) {
            pl_fmt fmt = pl_find_named_fmt(gpu, img ? "r8" : "rgba8");
            if (!fmt ||
                !pl_tex_recreate(gpu, &layer->tex,
                                 pl_tex_params(.w = w, .h = h, .format = fmt, .host_writable = true,
                                               .sampleable = true)) ||
                !pl_tex_upload(gpu, pl_tex_transfer_params(.tex = layer->tex,
                                                           .ptr = img ? img->bitmap : b->rgba,
                                                           .row_pitch = img ? img->stride : 4 * w)))
                return false;
            o->mask_bytes += (uint64_t)w * h * (img ? 1 : 4);
        }
        if (img)
            img = img->next;
        else
            b = b->next;
    }
    return true;
}

static bool overlay(Decoder *d, Output *o, ASS_Image *img, int changed) {
    if (!changed && !d->overlay_dirty)
        return true;
    d->overlay_dirty = !upload_overlays(d, o, img, changed == 1 && !d->overlay_dirty);
    if (d->overlay_dirty)
        clear_overlays(d);
    return !d->overlay_dirty;
}
#endif
#ifdef VIDEO_VK
int video_render_gpu(Decoder *d, Output *o, Slot **slot, int hdr, int64_t now) {
    pl_gpu gpu = d->device->gpu;
    Slot *s = *slot;
    if (s && (s->width != o->width || s->height != o->height || s->hdr != hdr)) {
        // Only matching slots may be reused. Rust retires the mismatched slot
        // after waiting for its last successful timeline signal.
        return AVERROR(EINVAL);
    }
    if (!s) {
        pl_fmt fmt = pl_find_named_fmt(gpu, hdr ? "rgba16f" : "rgba8");
        if (!fmt)
            return AVERROR(ENOSYS);
        s = *slot = calloc(1, sizeof(*s));
        if (!s)
            return AVERROR(ENOMEM);
        s->width = o->width;
        s->height = o->height;
        s->hdr = hdr;
        s->texture = pl_tex_create(gpu, pl_tex_params(.w = s->width, .h = s->height, .format = fmt,
                                                      .renderable = true, .sampleable = true,
                                                      .storable = fmt->caps & PL_FMT_CAP_STORABLE));
        s->ready.sem =
            pl_vulkan_sem_create(gpu, pl_vulkan_sem_params(.type = VK_SEMAPHORE_TYPE_TIMELINE));
        if (!s->texture || !s->ready.sem)
            return AVERROR(ENOMEM);
    } else {
        // A slot returns to the pool only after the external texture was retired.
        pl_vulkan_release_ex(
            gpu, pl_vulkan_release_params(.tex = s->texture,
                                          .layout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                                          .qf = VK_QUEUE_FAMILY_IGNORED, .semaphore = s->ready));
    }
    int changed = 0;
    ASS_Image *images = subtitles(d, o, &changed, now);
    if (!overlay(d, o, images, changed))
        return AVERROR_EXTERNAL;
    struct pl_frame src = {0};
    AVFrame *input = d->frame;
    if (input->format == AV_PIX_FMT_CUDA)
        input = cuda_to_vulkan(d, input);
    if (!input ||
        !pl_map_avframe_ex(gpu, &src, pl_avframe_params(.frame = input, .tex = d->planes)))
        return AVERROR_EXTERNAL;
    // Playback uses coded orientation. Only previews bake in stream rotation.
    src.rotation = d->held ? d->rotation : PL_ROTATION_0;
    if (!o->hardware) {
        int bytes =
            av_image_get_buffer_size(d->frame->format, d->frame->width, d->frame->height, 1);
        if (bytes > 0)
            o->upload_bytes = (uint64_t)bytes;
    }
    struct pl_frame dst = {
        .num_planes = 1,
        .planes = {{.texture = s->texture, .components = 4, .component_mapping = {0, 1, 2, 3}}},
        .repr = pl_color_repr_rgb,
        .color = hdr ? pl_color_space_hdr10 : pl_color_space_srgb,
        .overlays = d->overlays,
        .num_overlays = d->n_overlays};
    struct pl_render_params params = pl_render_default_params;
    params.info_callback = pass_time;
    params.info_priv = &o->pass_ns;
    bool ok = pl_render_image(d->rr, &src, &dst, &params);
    pl_unmap_avframe(gpu, &src);
    if (!ok)
        return AVERROR_EXTERNAL;
    VkImage image = pl_vulkan_unwrap(gpu, s->texture, NULL, NULL);
    pl_vulkan_sem ready = s->ready;
    ready.value++;
    if (!pl_vulkan_hold_ex(
            gpu, pl_vulkan_hold_params(.tex = s->texture,
                                       .layout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                                       .qf = VK_QUEUE_FAMILY_IGNORED, .semaphore = ready)))
        return AVERROR_EXTERNAL;
    s->ready = ready;
    pl_gpu_flush(gpu);
    o->image = vk_handle_to_u64(image);
    o->sem = vk_handle_to_u64(s->ready.sem);
    o->value = s->ready.value;
    return 0;
}
#elif defined(VIDEO_D3D)
#include "d3d_render.h"
#else
const void *video_pixel_buffer(Decoder *d, int *rotation) {
    *rotation = d->held ? d->rotation : 0;
    return d->frame->format == AV_PIX_FMT_VIDEOTOOLBOX ? d->frame->data[3] : NULL;
}
#endif
#include "tone_map.h"

int video_rgba_size(const Output *o) {
    return av_image_get_buffer_size(AV_PIX_FMT_RGBA, o->width, o->height, 1);
}

// The caller owns the packed RGBA destination for the lifetime of the frame.
int video_render_rgba(Decoder *d, Output *o, uint8_t *rgba) {
    AVFrame *f = d->frame;
    if (f->hw_frames_ctx) {
        av_frame_unref(d->download);
        int ret = av_hwframe_transfer_data(d->download, f, 0);
        if (ret < 0)
            return ret;
        av_frame_copy_props(d->download, f);
        f = d->download;
        int bytes = av_image_get_buffer_size(f->format, f->width, f->height, 1);
        if (bytes > 0)
            o->download_bytes = (uint64_t)bytes;
    }
    int ret = tone_map(d, &f);
    if (ret < 0 && ret != AVERROR_FILTER_NOT_FOUND)
        return ret;
    // Rotate thumbnail pixels after downscaling. Keep ordinary playback unchanged.
    int turns = d->held ? d->rotation : 0;
    int w = turns & 1 ? o->height : o->width;
    int h = turns & 1 ? o->width : o->height;
    // MJPEG preview tracks commonly use the legacy full-range aliases.
    // swscale normalizes them internally, invalidating its cache on each call.
    enum AVPixelFormat format = f->format;
    if (d->held) {
        switch (format) {
        case AV_PIX_FMT_YUVJ420P: format = AV_PIX_FMT_YUV420P; break;
        case AV_PIX_FMT_YUVJ422P: format = AV_PIX_FMT_YUV422P; break;
        case AV_PIX_FMT_YUVJ444P: format = AV_PIX_FMT_YUV444P; break;
        default: break;
        }
    }
    d->sws = sws_getCachedContext(d->sws, f->width, f->height, format, w, h,
                                  AV_PIX_FMT_RGBA, SWS_BILINEAR, NULL, NULL, NULL);
    if (!d->sws)
        return AVERROR(ENOSYS);
    int *coeff = (int *)sws_getCoefficients(f->colorspace == AVCOL_SPC_UNSPECIFIED ? SWS_CS_ITU709
                                                                                   : f->colorspace);
    int full_range = format != f->format || f->color_range == AVCOL_RANGE_JPEG;
    sws_setColorspaceDetails(d->sws, coeff, full_range, coeff, 1, 0, 65536, 65536);
    int stride[4] = {4 * w};
    uint8_t *planes[4] = {rgba};
    if (sws_scale(d->sws, (const uint8_t *const *)f->data, f->linesize, 0, f->height, planes,
                  stride) != h)
        return AVERROR_EXTERNAL;
    // The Rust caller rotates the packed thumbnail and composites subtitle layers.
    return turns;
}
