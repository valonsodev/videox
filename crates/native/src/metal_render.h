static int render_gpu(Decoder *d, Output *o, Slot **slot, int hdr, int64_t delay) {
    if (d->frame->format != AV_PIX_FMT_VIDEOTOOLBOX)
        return AVERROR(ENOSYS);
    @autoreleasepool {
        CVPixelBufferRef buffer = (CVPixelBufferRef)d->frame->data[3];
        if (!buffer || !CVPixelBufferGetIOSurface(buffer))
            return AVERROR(ENOSYS);
        CIContext *context = (__bridge CIContext *)d->device->context;
        id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)d->device->queue;
        MTLPixelFormat format = hdr ? MTLPixelFormatRGBA16Float : MTLPixelFormatRGBA8Unorm;
        Slot *s = *slot;
        if (!s)
            s = *slot = calloc(1, sizeof(*s));
        if (!s)
            return AVERROR(ENOMEM);
        id<MTLTexture> tex = (__bridge id<MTLTexture>)s->texture;
        if (!tex || tex.width != (NSUInteger)o->width || tex.height != (NSUInteger)o->height ||
            tex.pixelFormat != format) {
            if (s->texture) {
                CFRelease(s->texture);
                s->texture = NULL;
            }
            MTLTextureDescriptor *desc =
                [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                                   width:o->width
                                                                  height:o->height
                                                               mipmapped:NO];
            desc.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite |
                         MTLTextureUsageRenderTarget;
            desc.storageMode = MTLStorageModePrivate;
            tex = [queue.device newTextureWithDescriptor:desc];
            s->texture = (__bridge_retained void *)tex;
            if (!tex)
                return AVERROR(ENOMEM);
        }
        NSDictionary *opts = nil;
        if (@available(macOS 14.0, *))
            opts = @{kCIImageToneMapHDRtoSDR : @(!hdr)};
        CIImage *image = [CIImage imageWithCVPixelBuffer:buffer options:opts];
        if (!image)
            return AVERROR_EXTERNAL;
        if (d->held && d->rotation) {
            const int orientation[] = {1, 6, 3, 8}; // EXIF clockwise quarter turns
            image = [image imageByApplyingOrientation:orientation[d->rotation]];
        }
        if (image.extent.size.width <= 0 || image.extent.size.height <= 0)
            return AVERROR_EXTERNAL;
        CGFloat sx = (CGFloat)o->width / image.extent.size.width,
                sy = (CGFloat)o->height / image.extent.size.height;
        if (sx != 1 || sy != 1)
            image = [image imageByApplyingTransform:CGAffineTransformMakeScale(sx, sy)];
        int changed = 0;
        for (ASS_Image *m = subtitles(d, o, &changed, delay); m; m = m->next) {
            if (m->w <= 0 || m->h <= 0 || m->stride < m->w)
                continue;
            // libass only guarantees (h - 1) * stride + w bytes; Core Image
            // reads bytesPerRow * height.
            NSMutableData *pixels =
                [NSMutableData dataWithLength:(size_t)m->h * (size_t)m->stride];
            if (!pixels)
                return AVERROR(ENOMEM);
            memcpy(pixels.mutableBytes, m->bitmap,
                   (size_t)(m->h - 1) * (size_t)m->stride + (size_t)m->w);
            CIImage *mask = [CIImage imageWithBitmapData:pixels
                                             bytesPerRow:m->stride
                                                    size:CGSizeMake(m->w, m->h)
                                                  format:kCIFormatA8
                                              colorSpace:nil];
            CGAffineTransform place =
                CGAffineTransformMake(1, 0, 0, -1, m->dst_x, o->height - m->dst_y);
            CIColor *ink = [CIColor colorWithRed:(m->color >> 24) / 255.0
                                           green:((m->color >> 16) & 255) / 255.0
                                            blue:((m->color >> 8) & 255) / 255.0
                                           alpha:(255 - (m->color & 255)) / 255.0];
            // Mask the ink first, then composite over so ink alpha also applies.
            image = [[[CIImage imageWithColor:ink]
                imageByApplyingFilter:@"CIBlendWithAlphaMask"
                  withInputParameters:@{
                      kCIInputBackgroundImageKey : [CIImage emptyImage],
                      kCIInputMaskImageKey : [mask imageByApplyingTransform:place]
                  }] imageByCompositingOverImage:image];
            o->mask_bytes += (uint64_t)m->w * m->h;
        }
        Bitmap *b = d->bitmaps;
        for (int i = 0; i < d->visible && b; i++, b = b->next) {
            if (b->w <= 0 || b->h <= 0)
                continue;
            size_t row = (size_t)b->w * 4;
            NSData *pixels = [NSData dataWithBytes:b->rgba length:row * (size_t)b->h];
            if (!pixels)
                return AVERROR(ENOMEM);
            CIImage *layer = [CIImage imageWithBitmapData:pixels
                                              bytesPerRow:row
                                                     size:CGSizeMake(b->w, b->h)
                                                   format:kCIFormatRGBA8
                                               colorSpace:nil];
            CGAffineTransform place =
                CGAffineTransformMake(sx, 0, 0, -sy, b->x * sx, o->height - b->y * sy);
            image = [[[layer imageByPremultiplyingAlpha] imageByApplyingTransform:place]
                imageByCompositingOverImage:image];
            o->mask_bytes += row * (size_t)b->h;
        }
        // Core Image's origin is bottom-left, and row 0 of a Metal texture is the top.
        image = [image imageByApplyingTransform:CGAffineTransformMake(1, 0, 0, -1, 0, o->height)];
        CGColorSpaceRef space =
            CGColorSpaceCreateWithName(hdr ? kCGColorSpaceITUR_2100_PQ : kCGColorSpaceSRGB);
        id<MTLCommandBuffer> command = [queue commandBuffer];
        if (!space || !command) {
            if (space)
                CGColorSpaceRelease(space);
            return AVERROR_EXTERNAL;
        }
        [context render:image
             toMTLTexture:tex
            commandBuffer:command
                   bounds:CGRectMake(0, 0, o->width, o->height)
               colorSpace:space];
        CGColorSpaceRelease(space);
        [command commit];
        // Complete on the decode worker before the host's queue samples the texture.
        [command waitUntilCompleted];
        if (command.status != MTLCommandBufferStatusCompleted)
            return AVERROR_EXTERNAL;
        o->image = (uintptr_t)s->texture;
        CFTimeInterval pass = command.GPUEndTime - command.GPUStartTime;
        o->pass_ns = pass > 0 ? (uint64_t)(pass * 1e9) : 0;
        return 0;
    }
}
