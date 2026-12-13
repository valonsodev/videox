// FFmpeg bitmap subtitle palettes are packed as native-endian AARRGGBB.
// Convert only subtitle rectangles, never the underlying video.
typedef struct Bitmap {
    struct Bitmap *next;
    int64_t start, end;
    int x, y, w, h;
    uint8_t rgba[];
} Bitmap;

static void discard_bitmap(Bitmap **link) {
    Bitmap *b = *link;
    *link = b->next;
    free(b);
}

static void bitmap_packet(Bitmap **head, const AVSubtitle *sub, int64_t pts) {
    int64_t start = av_sat_add64(pts, (int64_t)sub->start_display_time * 1000);
    int64_t end = sub->end_display_time == UINT32_MAX
                      ? INT64_MAX
                      : av_sat_add64(pts, (int64_t)sub->end_display_time * 1000);
    size_t remaining = 64 * 1024 * 1024;
    Bitmap **tail = head;
    for (; *tail; tail = &(*tail)->next) {
        Bitmap *b = *tail;
        if (b->end > start)
            b->end = start;
        size_t used = sizeof(Bitmap) + (size_t)b->w * b->h * 4;
        remaining = used >= remaining ? 0 : remaining - used;
    }
    for (unsigned i = 0; i < sub->num_rects; i++) {
        AVSubtitleRect *r = sub->rects[i];
        if (r->type != SUBTITLE_BITMAP || r->w < 1 || r->h < 1 || r->x < 0 || r->y < 0 ||
            !r->data[0] || !r->data[1] || r->linesize[0] < r->w)
            continue;
        int n = av_image_get_buffer_size(AV_PIX_FMT_RGBA, r->w, r->h, 1);
        if (n < 0 || sizeof(Bitmap) + n > remaining)
            continue;
        Bitmap *b = calloc(1, sizeof(Bitmap) + n);
        if (!b)
            return;
        remaining -= sizeof(Bitmap) + n;
        *tail = b;
        tail = &b->next;
        b->x = r->x;
        b->y = r->y;
        b->w = r->w;
        b->h = r->h;
        b->start = start;
        b->end = end;
        for (int y = 0; y < r->h; y++) {
            for (int x = 0; x < r->w; x++) {
                int index = r->data[0][(size_t)y * r->linesize[0] + x];
                if (index >= r->nb_colors)
                    continue;
                uint32_t argb;
                memcpy(&argb, r->data[1] + 4 * index, 4);
                uint8_t *pixel = b->rgba + 4 * (y * r->w + x);
                pixel[0] = argb >> 16;
                pixel[1] = argb >> 8;
                pixel[2] = argb;
                pixel[3] = argb >> 24;
            }
        }
    }
}
