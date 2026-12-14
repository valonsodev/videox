#ifdef VIDEO_D3D
#define COBJMACROS
#define WIDL_C_INLINE_WRAPPERS
#define WIDL_EXPLICIT_AGGREGATE_RETURNS
#define INITGUID
#endif
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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

// Only opaque pointers cross the API. All timestamps use microseconds relative
// to the start of the presentation, including streams with nonzero origins.
typedef int (*VideoAbortCb)(const void *ctx);
typedef struct {
    AVFormatContext *fmt;
    VideoAbortCb is_aborted;
    const void *abort_ctx;
    int64_t origin;
} Source;
typedef struct {
    int id, type, width, height, depth, primaries, transfer, matrix, range;
    int sar_num, sar_den, rotation;
    int64_t start, duration, bitrate;
    const char *name, *language, *title, *variant_bitrate;
} Info;
typedef struct {
    int stream, size, key;
    int64_t duration, pts, pos;
} PacketMeta;

static int stream_rotation_turns(const AVStream *st) {
    const AVPacketSideData *sd = av_packet_side_data_get(
        st->codecpar->coded_side_data, st->codecpar->nb_coded_side_data,
        AV_PKT_DATA_DISPLAYMATRIX);
    if (!sd || sd->size < 9 * (int)sizeof(int32_t))
        return 0;
    double rot = av_display_rotation_get((const int32_t *)sd->data);
    if (rot != rot)
        return 0;
    int q = (int)(4.5 - rot / 90.0);
    return (q % 4 + 4) % 4;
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
int video_open(Source *src, const char *url, const char *headers) {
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
    src->origin = src->fmt->start_time == AV_NOPTS_VALUE ? 0 : src->fmt->start_time;
    return 0;
}
int video_info(Source *s, int i, Info *out) {
    AVFormatContext *f = s->fmt;
    if (i < 0) {
        // HLS VOD seeks by segment even when HTTP cannot seek the playlist.
        // Ordinary byte streams need a seekable AVIOContext regardless of duration.
        int can_seek =
            !strcmp(f->iformat->name, "hls")
                ? f->duration > 0
                : f->pb && (f->pb->seekable & (AVIO_SEEKABLE_NORMAL | AVIO_SEEKABLE_TIME));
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
        int rot = p->codec_type == AVMEDIA_TYPE_VIDEO ? stream_rotation_turns(st) * 90 : 0;
        *out = (Info){.id = i,
                      .type = p->codec_type,
                      .width = p->width,
                      .height = p->height,
                      .sar_num = sar.num > 0 && sar.den > 0 ? sar.num : 1,
                      .sar_den = sar.num > 0 && sar.den > 0 ? sar.den : 1,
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
                      .start = av_sat_sub64(av_rescale_q(c->start, c->time_base, AV_TIME_BASE_Q),
                                            s->origin),
                      .duration = av_rescale_q(c->end - c->start, c->time_base, AV_TIME_BASE_Q)};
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
int video_seek(Source *s, int64_t us) {
    if (interrupted(s))
        return AVERROR_EXIT;
    video_reset_io(s);
    int64_t target = av_sat_add64(s->origin, us);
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
                   : av_sat_sub64(av_rescale_q(pkt->pts, time, AV_TIME_BASE_Q), s->origin),
        .pos = pkt->pos,
    };
    return 1;
}

typedef struct {
    int width, height, hardware;
    int64_t pts, duration;
    uint64_t image, sem, value, pass_ns, mask_bytes, upload_bytes, download_bytes;
    const uint8_t *pixels;
    int samples;
    int decoder, depth, primaries, transfer, matrix, range;
} Output;
#include "bitmap.h"
typedef struct {
    Device *device;
    AVCodecContext *codec, *subtitle;
    AVRational time, sub_time;
    int64_t origin, next, sub_origin, preroll_pos;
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
    uint8_t *buf;
    unsigned capacity;
    ASS_Library *library;
    ASS_Renderer *renderer;
    ASS_Track *track;
    Bitmap *bitmaps;
    int visible, sub_width, sub_height, rotation;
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
static AVCodecContext *open_codec(AVStream *st, Device *d, int thumbnail_threads,
                                  int decode_backend) {
    AVBufferRef *hw_ctx = NULL;
    const AVCodec *codec = NULL;
    if (d) {
#ifdef VIDEO_VK
        hw_ctx = decoder_device(d, decode_backend);
#else
        (void)decode_backend;
        hw_ctx = av_buffer_ref(d->hw);
#endif
        if (!hw_ctx)
            return NULL;
        AVHWDeviceContext *hw = (void *)hw_ctx->data;
        codec = find_hw_decoder(st->codecpar->codec_id, hw->type);
    } else {
        (void)decode_backend;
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
    c->thread_count = c->codec_type == AVMEDIA_TYPE_VIDEO ? 4 : 1;
    if (thumbnail_threads && !hw_ctx) {
        // A preview often drains after a single key packet. Parallelize work
        // within that picture without buffering subsequent frames.
        c->thread_type = FF_THREAD_SLICE;
        c->thread_count = thumbnail_threads;
    }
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
    d->next = 0;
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
    av_free(d->buf);
    if (d->track)
        ass_free_track(d->track);
    if (d->renderer)
        ass_renderer_done(d->renderer);
    if (d->library)
        ass_library_done(d->library);
    free(d);
}
Decoder *video_decoder(Source *s, int stream, int sub, Device *device, int rate, int channels,
                       Source *sidecar, int thumbnail_threads, int decode_backend) {
    Source *subs = sidecar ? sidecar : s;
    if ((unsigned)stream >= s->fmt->nb_streams ||
        (sub >= 0 && (unsigned)sub >= subs->fmt->nb_streams))
        return NULL;
    Decoder *d = calloc(1, sizeof(*d));
    if (!d)
        return NULL;
    AVStream *st = s->fmt->streams[stream];
    if (thumbnail_threads && !(d->held = av_frame_alloc()))
        goto fail;
    d->codec = open_codec(st, device, thumbnail_threads, decode_backend);
    if (!d->codec && device)
        d->codec = open_codec(st, NULL, thumbnail_threads, 0);
    d->frame = av_frame_alloc();
    d->download = av_frame_alloc();
    d->mapped = av_frame_alloc();
    if (!d->codec || !d->frame || !d->download || !d->mapped)
        goto fail;
    d->rate = rate;
    d->channels = channels;
    d->origin = s->origin;
    d->time = st->time_base;
    d->device = device;
    d->rotation = st->codecpar->codec_type == AVMEDIA_TYPE_VIDEO ? stream_rotation_turns(st) : 0;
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
        d->sub_origin = sidecar ? 0 : s->origin;
        d->sub_time = subtitle->time_base;
        d->subtitle = open_codec(subtitle, NULL, 0, 0);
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

static int64_t subtitle_pts(int64_t pts, int64_t packet, AVRational time, int64_t origin,
                            int64_t next) {
    if (pts == AV_NOPTS_VALUE && packet != AV_NOPTS_VALUE)
        pts = av_rescale_q(packet, time, AV_TIME_BASE_Q);
    return pts == AV_NOPTS_VALUE ? next : av_sat_sub64(pts, origin);
}
int video_send(Decoder *d, const AVPacket *pkt) { return avcodec_send_packet(d->codec, pkt); }
void video_sub(Decoder *d, const AVPacket *pkt) {
    if (!d->subtitle || (d->preroll_pos > 0 && pkt->pos >= 0 && pkt->pos <= d->preroll_pos))
        return;
    AVSubtitle sub = {0};
    int got = 0;
    if (avcodec_decode_subtitle2(d->subtitle, &sub, &got, pkt) >= 0 && got) {
        int64_t pts = subtitle_pts(sub.pts, pkt->pts, d->sub_time, d->sub_origin, d->next);
        if (!sub.num_rects || sub.rects[0]->type == SUBTITLE_BITMAP)
            bitmap_packet(&d->bitmaps, &sub, pts);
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
void video_preroll(Source *s, Decoder *d, int sub, int64_t target) {
    AVFormatContext *fmt = s->fmt;
    if (!d->subtitle || (unsigned)sub >= fmt->nb_streams || target <= 0 || !fmt->url ||
        !strstr(fmt->iformat->name, "matroska"))
        return;
    const char *protocol = avio_find_protocol_name(fmt->url);
    if (!protocol || strcmp(protocol, "file") || video_seek(s, FFMAX(0, target - 30000000)) < 0)
        return;

    AVPacket *pkt = av_packet_alloc();
    if (!pkt)
        return;
    int64_t last = 0;
    int64_t budget = 64 * 1024 * 1024;
    int64_t stop = av_sat_add64(s->origin, target);
    for (int i = 0; i < 8192 && budget > 0 && !interrupted(s); i++) {
        if (av_read_frame(fmt, pkt) < 0)
            break;
        budget -= pkt->size;
        AVStream *stream = fmt->streams[pkt->stream_index];
        int64_t ts = pkt->dts == AV_NOPTS_VALUE ? pkt->pts : pkt->dts;
        if (ts != AV_NOPTS_VALUE && av_compare_ts(ts, stream->time_base, stop, AV_TIME_BASE_Q) > 0)
            break;
        if (pkt->stream_index == sub && pkt->pos > 0) {
            video_sub(d, pkt);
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
                 ? d->next
                 : av_sat_sub64(av_rescale_q(f->best_effort_timestamp, d->time, AV_TIME_BASE_Q),
                                d->origin);
    o->duration = av_rescale_q(f->duration, d->time, AV_TIME_BASE_Q);
    d->next = av_sat_add64(o->pts, o->duration);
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
int video_audio(Decoder *d, Output *o) {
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
    av_fast_malloc(&d->buf, &d->capacity, (size_t)FFMAX(n, 1) * d->channels * sizeof(float));
    if (!d->buf)
        return AVERROR(ENOMEM);
    o->pts -= av_rescale(swr_get_delay(d->swr, f->sample_rate), 1000000, f->sample_rate);
    int count = swr_convert(d->swr, &d->buf, n, (const uint8_t **)f->extended_data, f->nb_samples);
    if (count < 0)
        return count;
    o->samples = count * d->channels;
    o->pixels = d->buf;
    return 0;
}
static ASS_Image *subtitles(Decoder *d, Output *o, int *changed, int64_t delay) {
    if (!d->renderer)
        return NULL;
    ass_set_frame_size(d->renderer, o->width, o->height);
    ass_set_storage_size(d->renderer, d->frame->width, d->frame->height);
    int64_t now = av_sat_sub64(o->pts, delay);
    ASS_Image *images = ass_render_frame(d->renderer, d->track, now / 1000, changed);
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
static int render_gpu(Decoder *d, Output *o, Slot **slot, int hdr, int64_t delay) {
    pl_gpu gpu = d->device->gpu;
    Slot *s = *slot;
    if (s && (s->width != o->width || s->height != o->height || s->hdr != hdr)) {
        video_slot_free(d->device, s);
        s = *slot = NULL;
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
    ASS_Image *images = subtitles(d, o, &changed, delay);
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
#include "metal_render.h"
#endif
#include "tone_map.h"
int video_render_gpu(Decoder *d, Output *o, Slot **slot, int hdr, int64_t delay) {
#ifdef VIDEO_D3D
    // Serialize the shared immediate context and fence with FFmpeg.
    device_lock(d->device, true);
    int rc = render_gpu(d, o, slot, hdr, delay);
    device_lock(d->device, false);
    return rc;
#else
    return render_gpu(d, o, slot, hdr, delay);
#endif
}

int video_rgba_size(const Output *o) {
    return av_image_get_buffer_size(AV_PIX_FMT_RGBA, o->width, o->height, 1);
}

// The caller owns the packed RGBA destination for the lifetime of the frame.
int video_render_rgba(Decoder *d, Output *o, uint8_t *rgba, int64_t delay) {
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
    if (turns) {
        av_fast_malloc(&d->buf, &d->capacity, (size_t)w * h * 4 + 64);
        if (!d->buf)
            return AVERROR(ENOMEM);
    }
    uint8_t *planes[4] = {turns ? d->buf : rgba};
    if (sws_scale(d->sws, (const uint8_t *const *)f->data, f->linesize, 0, f->height, planes,
                  stride) != h)
        return AVERROR_EXTERNAL;
    if (turns) {
        for (int y = 0; y < h; y++)
            for (int x = 0; x < w; x++) {
                int dx = turns == 1 ? h - 1 - y : turns == 2 ? w - 1 - x : y;
                int dy = turns == 1 ? x : turns == 2 ? h - 1 - y : w - 1 - x;
                memcpy(rgba + 4 * ((size_t)dy * (size_t)o->width + (size_t)dx),
                       d->buf + 4 * ((size_t)y * (size_t)w + (size_t)x), 4);
            }
        return 0; // Thumbnail decoders never composite subtitles.
    }
#ifdef VIDEO_PL
    // A CPU render consumes libass's change flag too. Refresh cached masks
    // when the next frame can use the GPU again.
    d->overlay_dirty = true;
#endif
    int changed;
    for (ASS_Image *m = subtitles(d, o, &changed, delay); m; m = m->next) {
        int opacity = 255 - (m->color & 255);
        if (!opacity)
            continue;
        for (int y = 0; y < m->h; y++) {
            int dy = y + m->dst_y;
            if ((unsigned)dy >= (unsigned)o->height)
                continue;
            for (int x = 0; x < m->w; x++) {
                int dx = x + m->dst_x;
                if ((unsigned)dx >= (unsigned)o->width)
                    continue;
                int a = m->bitmap[(size_t)y * m->stride + x] * opacity / 255;
                if (!a)
                    continue;
                uint8_t *dst = rgba + (size_t)dy * (size_t)stride[0] + 4 * (size_t)dx;
                for (int c = 0; c < 3; c++)
                    dst[c] =
                        (dst[c] * (255 - a) + ((m->color >> (24 - c * 8)) & 255) * a + 127) / 255;
            }
        }
    }
    Bitmap *b = d->bitmaps;
    for (int i = 0; i < d->visible; i++, b = b->next) {
        if (b->x >= f->width || b->y >= f->height)
            continue;
        int left = av_rescale_rnd(b->x, o->width, f->width, AV_ROUND_UP);
        int top = av_rescale_rnd(b->y, o->height, f->height, AV_ROUND_UP);
        for (int y = top; y < o->height; y++) {
            int by = (int64_t)y * f->height / o->height - b->y;
            if (by >= b->h)
                break;
            for (int x = left; x < o->width; x++) {
                int bx = (int64_t)x * f->width / o->width - b->x;
                if (bx >= b->w)
                    break;
                const uint8_t *src = b->rgba + 4 * (by * b->w + bx);
                if (!src[3])
                    continue;
                uint8_t *dst = rgba + (size_t)y * (size_t)stride[0] + 4 * (size_t)x;
                for (int c = 0; c < 3; c++)
                    dst[c] = (src[c] * src[3] + dst[c] * (255 - src[3]) + 127) / 255;
            }
        }
    }
    return 0;
}
