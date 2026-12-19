// The test frontend renders into an IOSurface-backed Metal texture, then reads
// it solely to run the same pixel oracles as the software conformance probe.
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include "libretro.h"

typedef bool (*Encode)(void *, void *, void *);
typedef bool (*Render)(uint32_t, uint32_t, Encode, void *);
static retro_video_refresh_t check_frame;
static unsigned frames;

static bool submit(uint32_t w, uint32_t h, void *borrowed, Encode encode, void *context) {
    @autoreleasepool {
        static id<MTLCommandQueue> queue;
        static CVMetalTextureCacheRef cache;
        static CVPixelBufferRef buffer;
        static uint32_t pixels[1024 * 624];
        if (!queue) {
            id<MTLDevice> device = MTLCreateSystemDefaultDevice();
            queue = [device newCommandQueue];
            if (!queue || CVMetalTextureCacheCreate(NULL, NULL, device, NULL, &cache)) return false;
        }
        if (!w || w > 1024 || !h || h > 624) return false;
        if (!buffer || w != CVPixelBufferGetWidth(buffer) || h != CVPixelBufferGetHeight(buffer)) {
            if (buffer) CVPixelBufferRelease(buffer);
            buffer = NULL;
            NSDictionary *attrs = @{(id)kCVPixelBufferIOSurfacePropertiesKey: @{},
                                    (id)kCVPixelBufferMetalCompatibilityKey: @YES};
            if (CVPixelBufferCreate(NULL, w, h, kCVPixelFormatType_32BGRA,
                                    (__bridge CFDictionaryRef)attrs, &buffer)) return false;
        }
        CVMetalTextureRef view = NULL;
        NSDictionary *attrs = @{(id)kCVMetalTextureUsage: @(borrowed ? MTLTextureUsageShaderWrite : MTLTextureUsageRenderTarget)};
        if (CVMetalTextureCacheCreateTextureFromImage(NULL, cache, buffer, (__bridge CFDictionaryRef)attrs,
                MTLPixelFormatBGRA8Unorm, w, h, 0, &view)) return false;
        id<MTLCommandQueue> active = borrowed ? (__bridge id<MTLCommandQueue>)borrowed : queue;
        id<MTLCommandBuffer> cb = [active commandBuffer];
        bool ok = encode(context, (__bridge void *)cb, (__bridge void *)CVMetalTextureGetTexture(view));
        if (ok) {
            [cb commit];
            [cb waitUntilCompleted];
            ok = cb.status == MTLCommandBufferStatusCompleted;
        }
        CFRelease(view);
        if (!ok || CVPixelBufferLockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly)) return false;
        size_t pitch = CVPixelBufferGetBytesPerRow(buffer);
        const uint8_t *base = CVPixelBufferGetBaseAddress(buffer);
        for (size_t y = 0; y < h; ++y) {
            const uint32_t *row = (const uint32_t *)(base + y * pitch);
            for (size_t x = 0; x < w; ++x) pixels[y*w+x] = row[x] & 0x00ffffff;
        }
        CVPixelBufferUnlockBaseAddress(buffer, kCVPixelBufferLock_ReadOnly);
        check_frame(pixels, w, h, w * sizeof(uint32_t));
        frames++;
        return true;
    }
}

static bool render(uint32_t w, uint32_t h, Encode encode, void *context) {
    return submit(w,h,NULL,encode,context);
}

bool probe_get_metal(void *data) {
    if (data && *(uint32_t *)data == 2 && getenv("OBELISK_PROBE_METAL_V2")) {
        struct { uint32_t version; bool (*submit)(uint32_t,uint32_t,void *,Encode,void *); } *v2 = data;
        v2->submit = submit;
        return true;
    }
    struct { uint32_t version; Render render; } *iface = data;
    if (!iface || iface->version != 1) return false;
    iface->render = render;
    return true;
}
void probe_metal_oracle(retro_video_refresh_t callback) { check_frame = callback; }
unsigned probe_metal_frames(void) { return frames; }
