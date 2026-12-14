// Exercise native transitions that are difficult to force with a container fixture.
#define VIDEO_VK
#define VIDEO_PL
#include <libavformat/avformat.h>
#include <libplacebo/dummy.h>

static int uploads;
static bool upload_stub(pl_gpu gpu, const struct pl_tex_transfer_params *params) {
    return ++uploads != 2 && pl_tex_upload(gpu, params);
}
#define pl_tex_upload upload_stub
// Inject exact error codes without relying on OS file permissions.
static int read_result;
static int read_stub(AVFormatContext *fmt, AVPacket *packet) { return read_result; }
#define av_read_frame read_stub
#include "../../crates/native/src/media.c"
#undef av_read_frame
#undef pl_tex_upload
#include <assert.h>

static void test_overlay_recovery(void) {
    Device device = {.gpu = pl_gpu_dummy_create(NULL, NULL)};
    assert(device.gpu);
    Decoder d = {.device = &device};
    Output o = {0};
    uint8_t mask[] = {255, 255, 255, 255};
    ASS_Image second = {.w = 2, .h = 2, .stride = 2, .bitmap = mask};
    ASS_Image first = second;
    first.next = &second;
    assert(!overlay(&d, &o, &first, 2));
    assert(uploads == 2 && d.overlay_dirty && !d.overlays && d.n_overlays == 0);
    // libass reports no changes, but the incomplete upload needs a full retry.
    assert(overlay(&d, &o, &first, 0));
    assert(uploads == 4 && !d.overlay_dirty && d.n_overlays == 2);
    assert(overlay(&d, &o, &first, 0) && uploads == 4);
    o.mask_bytes = 0;
    first.dst_x = 17;
    second.dst_y = 9;
    assert(overlay(&d, &o, &first, 1));
    assert(d.overlays[0].parts->dst.x0 == 17 && d.overlays[1].parts->dst.y1 == 11);
    assert(uploads == 4 && o.mask_bytes == 0);
    d.overlay_dirty = true; // software fallback consumed the previous change
    assert(overlay(&d, &o, &first, 1) && uploads == 6 && o.mask_bytes == 8);
    assert(overlay(&d, &o, &first, 2) && uploads == 8 && o.mask_bytes == 16);
    clear_overlays(&d);
    pl_gpu_dummy_destroy(&device.gpu);
}

static void test_rgba_output(void) {
    Decoder *d = calloc(1, sizeof(*d));
    assert(d);
    AVFrame *f = d->frame = av_frame_alloc();
    assert(f);
    f->format = AV_PIX_FMT_RGBA;
    f->width = 13;
    f->height = 7;
    assert(av_frame_get_buffer(f, 0) == 0);
    for (int y = 0; y < f->height; y++)
        memset(f->data[0] + y * f->linesize[0], y + 1, f->width * 4);
    Output o = {.width = f->width, .height = f->height};
    int len = video_rgba_size(&o);
    assert(len == 13 * 7 * 4);
    uint8_t *rgba = malloc(len + 64);
    assert(rgba && video_render_rgba(d, &o, rgba) == 0);
    for (int i = 0; i < len; i++)
        assert(rgba[i] == i / (13 * 4) + 1);
    d->held = av_frame_alloc();
    assert(d->held);
    video_swap_picture(d);
    assert(d->held == f && !d->frame->width);
    video_swap_picture(d);
    for (int turns = 1; turns <= 3; turns++) {
        d->rotation = turns;
        o.width = turns == 2 ? 13 : 7;
        o.height = turns == 2 ? 7 : 13;
        assert(video_render_rgba(d, &o, rgba) == turns);
        for (int i = 0; i < len; i++)
            assert(rgba[i] == i / (13 * 4) + 1);
    }
    video_decoder_free(d);
    free(rgba);
}

static void test_vulkan_ffi_guards(void) {
    VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2};
    VkPhysicalDeviceDrmPropertiesEXT drm = {0};
    VkInstance instance = (VkInstance)(uintptr_t)1;
    VkPhysicalDevice physical = (VkPhysicalDevice)(uintptr_t)1;
    VkDevice device = (VkDevice)(uintptr_t)1;

    VideoVkPlan plan = {
        .graphics_family = 0,
        .host_queue = 1,
        .queue_create_flags = 0,
        .create_queue_count = 1,
        .ffmpeg_queue_count = 1,
    };
    plan.create_queues[0] = (VideoVkQueueCreate){.family_index = 0, .queue_count = 2};
    plan.ffmpeg_queues[0] = (VideoVkFfmpegQueue){
        .family_index = 0,
        .num_queues = 1,
        .flags = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT,
    };
    assert(video_vk_plan_valid(&plan));

    // Null / negative / inconsistent argument guards return NULL before touching Vulkan.
#define IMPORT(i, p, d, n, f, q) video_device_import(i, p, d, NULL, n, f, q, &drm, vkGetInstanceProcAddr)
    assert(!IMPORT(NULL, physical, device, 0, &features, &plan));
    assert(!IMPORT(instance, NULL, device, 0, &features, &plan));
    assert(!IMPORT(instance, physical, NULL, 0, &features, &plan));
    assert(!IMPORT(instance, physical, device, 0, NULL, &plan));
    assert(!IMPORT(instance, physical, device, 0, &features, NULL));
    assert(!IMPORT(instance, physical, device, -1, &features, &plan));
    assert(!IMPORT(instance, physical, device, 1, &features, &plan));

    // Malformed plan guards prevent OOB priorities/queues reads.
    VideoVkPlan bad = plan;
    bad.create_queue_count = 0;
    assert(!video_vk_plan_valid(&bad));
    assert(!IMPORT(instance, physical, device, 0, &features, &bad));
#undef IMPORT

    bad = plan;
    bad.create_queue_count = VIDEO_VK_MAX_QUEUES + 1;
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.create_queues[0].queue_count = 3; // exceeds priorities[2]
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.host_queue = 2;
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.queue_create_flags = 0x10; // unknown flag
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.graphics_family = 7; // absent from create_queues
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.create_queues[0].queue_count = 1; // mismatches host_queue + 1 (2)
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.ffmpeg_queues[0].flags = 0;
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.ffmpeg_queues[0].num_queues = 0;
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.ffmpeg_queue_count = 0;
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.create_queue_count = 2;
    bad.create_queues[1] = bad.create_queues[0]; // repeated family
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.ffmpeg_queues[0].family_index = 3; // never created
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.create_queues[0].family_index = VIDEO_VK_MAX_QUEUES;
    bad.graphics_family = VIDEO_VK_MAX_QUEUES;
    assert(!video_vk_plan_valid(&bad));

    bad = plan;
    bad.host_queue = 0; // shared queue 0 needs internal synchronization
    bad.create_queues[0].queue_count = 1;
    assert(!video_vk_plan_valid(&bad));
    bad.queue_create_flags = VK_DEVICE_QUEUE_CREATE_INTERNALLY_SYNCHRONIZED_BIT_KHR;
    assert(video_vk_plan_valid(&bad));

    Slot slot = {0};
    uint64_t sem = 1;
    assert(video_slot_ready(&slot, &sem) == 0 && sem == 0);
    video_slot_free(NULL, NULL);
}

static void test_unavailable_subtitle(void) {
    Source s = {.fmt = avformat_alloc_context()};
    assert(s.fmt);
    AVStream *video = avformat_new_stream(s.fmt, NULL);
    AVStream *sub = avformat_new_stream(s.fmt, NULL);
    assert(video && sub);
    video->codecpar->codec_type = AVMEDIA_TYPE_VIDEO;
    video->codecpar->codec_id = AV_CODEC_ID_MJPEG;
    video->time_base = sub->time_base = (AVRational){1, 1000};
    sub->codecpar->codec_type = AVMEDIA_TYPE_SUBTITLE;
    sub->codecpar->codec_id = AV_CODEC_ID_NONE;
    assert(!video_decoder(&s, 0, 1, NULL, 0, 0, NULL, &(DecodeConfig){.threads = 4}, &(int){0}));
    Decoder *plain = video_decoder(&s, 0, -1, NULL, 0, 0, NULL, &(DecodeConfig){.threads = 4}, &(int){0});
    assert(plain);
    video_decoder_free(plain);
    avformat_free_context(s.fmt);
}

int main(void) {
    test_unavailable_subtitle();
    test_vulkan_ffi_guards();
    test_overlay_recovery();
    test_rgba_output();
    Source source = {0};
    AVPacket *packet = av_packet_alloc();
    assert(packet);
    PacketMeta meta = {0};
    read_result = AVERROR(EPERM);
    assert(video_read_packet(&source, packet, &meta) == AVERROR(EPERM));
    read_result = AVERROR_EOF;
    assert(video_read_packet(&source, packet, &meta) == 0);
    av_packet_free(&packet);

    Decoder *d = calloc(1, sizeof(*d));
    assert(d);
    d->rate = 48000;
    d->channels = 2;
    AVFrame *f = d->frame = av_frame_alloc();
    assert(f);
    const int channels[] = {6, 2, 2, 2, 1, 2};
    const int rates[] = {48000, 48000, 44100, 44100, 32000, 48000};
    for (unsigned i = 0; i < FF_ARRAY_ELEMS(channels); ++i) {
        av_frame_unref(f);
        f->format = i < 3 ? AV_SAMPLE_FMT_FLTP : AV_SAMPLE_FMT_S16;
        f->sample_rate = rates[i];
        av_channel_layout_default(&f->ch_layout, channels[i]);
        f->nb_samples = f->sample_rate / 100;
        assert(av_frame_get_buffer(f, 0) >= 0);
        assert(av_samples_set_silence(f->extended_data, 0, f->nb_samples, channels[i], f->format) >=
               0);
        int64_t delay;
        int capacity = video_audio_size(d, &delay);
        assert(capacity > 0);
        float *samples = calloc(capacity, sizeof(float));
        assert(samples);
        int count = video_audio(d, samples, capacity);
        assert(count >= 800 && count <= 1000 && count <= capacity);
        assert(!av_channel_layout_compare(&f->ch_layout, &d->swr_layout));
        assert(d->swr_rate == rates[i] && d->swr_format == f->format);
        for (int n = 0; n < count; n++)
            assert(samples[n] == 0.f);
        free(samples);
    }
    video_decoder_free(d);
}
