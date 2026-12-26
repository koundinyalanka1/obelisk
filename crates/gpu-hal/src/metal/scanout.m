#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <stdatomic.h>
#include <time.h>

static id<MTLComputePipelineState> rasterPipeline(id<MTLDevice> device, const char *source, NSString *name) {
    id<MTLLibrary> library = [device newLibraryWithSource:@(source) options:nil error:NULL];
    id<MTLFunction> function = [library newFunctionWithName:name];
    return function ? [device newComputePipelineStateWithFunction:function error:NULL] : nil;
}

// Function constants 0 and 1 are the threadgroup size of the GS draw kernel.
static id<MTLComputePipelineState> gsDrawPipeline(id<MTLDevice> device, id<MTLLibrary> library, uint32_t side) {
    MTLFunctionConstantValues *size = [MTLFunctionConstantValues new];
    [size setConstantValue:&side type:MTLDataTypeUInt atIndex:0];
    [size setConstantValue:&side type:MTLDataTypeUInt atIndex:1];
    id<MTLFunction> function = [library newFunctionWithName:@"ps2_gs_draw" constantValues:size error:NULL];
    return function ? [device newComputePipelineStateWithFunction:function error:NULL] : nil;
}

// Slot references keep submitted buffers alive independently of this recorder.
@interface ObRecording : NSObject
@property(nonatomic,strong) id<MTLCommandBuffer> open;
@property(nonatomic,strong) id<MTLCommandBuffer> lastDraw;
@property(nonatomic,strong) id<MTLComputePipelineState> pair;
@property(nonatomic,strong) id<MTLComputePipelineState> gsBin;
@property(nonatomic,strong) id<MTLComputePipelineState> gsUpload;
@property(nonatomic,strong) id<MTLComputePipelineState> gsDraw;
@property(nonatomic) MTLSize gsDrawGroup;
@property(nonatomic) NSUInteger used;
@property(nonatomic) NSUInteger capacity;
@property(nonatomic) BOOL scratch;
@property(nonatomic) BOOL cache;
// Opt-in device time of GS command buffers, summed by completion handlers.
@property(nonatomic) BOOL gsTiming;
@end
@implementation ObRecording {
@public
    _Atomic uint64_t gsNanos;
    _Atomic uint64_t gsBuffers;
}
@end

static id<MTLCommandBuffer> nextPass(NSArray *resources) {
    ObRecording *group = resources.lastObject;
    if (!group.open || group.open.status != MTLCommandBufferStatusNotEnqueued) {
        id<MTLCommandQueue> queue = resources[3];
        group.open = [queue commandBuffer];
        group.used = 0;
    }
    return group.open;
}

static void endPass(NSArray *resources) {
    ObRecording *group = resources.lastObject;
    if (++group.used == group.capacity) {
        [group.open commit];
        group.open = nil;
    }
}
void *ob_metal_create(const char *source, const char *paired, const char *raster, const char *fill, const char *copy, const char *parallelDraw, size_t batchBytes, unsigned slotCount, const char *const *timing, const char *shufflePrefix, size_t scratchBytes, size_t cacheBytes, size_t gsBytes, unsigned maxLanes) {
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) return NULL;
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:@(source) options:nil error:&error];
        if (!library) return NULL;
        MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
        desc.vertexFunction = [library newFunctionWithName:@"screen_vertex"];
        desc.fragmentFunction = [library newFunctionWithName:(gsBytes ? @"ps2_gs_scanout" : @"ps1_scanout")];
        desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
        id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:desc error:&error];
        id<MTLBuffer> vram = [device newBufferWithLength:(gsBytes ?: 1024 * 512 * 2) options:MTLResourceStorageModeShared];
        if (gsBytes) {
            id<MTLCommandQueue> queue = [device newCommandQueue];
            if (!pipeline || !vram || !queue) return NULL;
            ObRecording *group = [ObRecording new];
            group.pair = rasterPipeline(device, paired, @"ps2_gs_scanout_pair");
            group.gsBin = rasterPipeline(device, fill, @"ps2_gs_bin");
            group.gsUpload = rasterPipeline(device, copy, @"ps2_gs_upload");
            // One lane per pixel of a 16 x 16 tile, or 64 lanes where this
            // device cannot run 256 lanes of the kernel.
            id<MTLLibrary> kernel = [device newLibraryWithSource:@(raster) options:nil error:NULL];
            uint32_t side = maxLanes < 256 ? 8 : 16;
            group.gsDraw = gsDrawPipeline(device, kernel, side);
            if (side == 16 && group.gsDraw.maxTotalThreadsPerThreadgroup < 256) {
                side = 8;
                group.gsDraw = gsDrawPipeline(device, kernel, side);
            }
            group.gsDrawGroup = MTLSizeMake(side, side, 1);
            if (!group.gsBin || !group.gsUpload || !group.gsDraw) return NULL;
            return (__bridge_retained void *)@[pipeline, vram, [NSNull null], queue, group];
        }
        id<MTLComputePipelineState> draw = rasterPipeline(device, raster, timing ? @"ps1_timing_serial" : @"ps1_raster");
        id<MTLComputePipelineState> fillPipeline = rasterPipeline(device, fill, @"ps1_fill");
        id<MTLComputePipelineState> copyPipeline = rasterPipeline(device, copy, @"ps1_copy");
        id<MTLComputePipelineState> parallel = rasterPipeline(device, parallelDraw, @"ps1_draw");
        id<MTLCommandQueue> queue = [device newCommandQueue];
        NSMutableArray *batch = [NSMutableArray arrayWithCapacity:slotCount];
        for (unsigned i = 0; i < slotCount; ++i) {
            id<MTLBuffer> input = [device newBufferWithLength:batchBytes options:MTLResourceStorageModeShared];
            if (!input) return NULL;
            [batch addObject:input];
        }
        if (!pipeline || !vram || !draw || !queue || !batch || !fillPipeline || !copyPipeline || !parallel) return NULL;
        NSMutableArray *resources = [@[pipeline, vram, draw, queue, batch, fillPipeline, parallel, copyPipeline] mutableCopy];
        if (timing) {
            NSArray *names = @[@"ps1_timing_bin", @"ps1_timing_prefix", @"ps1_timing_resolve", @"ps1_timing_shade"];
            for (unsigned i = 0; i < 4; ++i) {
                if (!timing[i][0]) { [resources addObject:[NSNull null]]; continue; }
                id<MTLComputePipelineState> pass = nil;
                if (i == 1 && shufflePrefix) {
                    if (@available(macOS 10.15, iOS 13.0, *)) {
                        if ([device supportsFamily:MTLGPUFamilyApple6])
                            pass = rasterPipeline(device, shufflePrefix, names[i]);
                    }
                }
                if (!pass) pass = rasterPipeline(device, timing[i], names[i]);
                if (!pass) return NULL;
                [resources addObject:pass];
            }
            id<MTLBuffer> scratch = [device newBufferWithLength:scratchBytes options:MTLResourceStorageModePrivate];
            if (!scratch) return NULL;
            [resources addObject:scratch];
            if (cacheBytes) {
                id<MTLBuffer> cache = [device newBufferWithLength:cacheBytes options:MTLResourceStorageModeShared];
                if (!cache) return NULL;
                [resources addObject:cache];
            }
        }
        ObRecording *group = [ObRecording new];
        group.pair = rasterPipeline(device, paired, @"ps1_scanout_pair");
        // Let the first half of the ring retire while the second half records. Exact receipts still submit immediately.
        group.capacity = cacheBytes ? MAX(1u, slotCount / 2) : 1;
        group.scratch = timing != NULL;
        group.cache = cacheBytes != 0;
        [resources addObject:group];
        return (__bridge_retained void *)resources;
    }
}

// Borrow the same queue as the VRAM compute passes until submit returns.
void *ob_metal_queue(void *objects) {
    NSArray *resources = (__bridge NSArray *)objects;
    ObRecording *group = resources.lastObject;
    if (group.open && group.open.status == MTLCommandBufferStatusNotEnqueued) [group.open commit];
    group.open = nil;
    return (__bridge void *)resources[3];
}

// Retain one reference while a traced V2 scan is outstanding, so the
// submitting slot can retire independently of timestamp collection.
void *ob_metal_take_draw(void *objects) {
    ObRecording *group = [(__bridge NSArray *)objects lastObject];
    id<MTLCommandBuffer> draw = group.lastDraw;
    group.lastDraw = nil;
    return (__bridge_retained void *)draw;
}

uint64_t ob_metal_now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW); }

static void interval(id<MTLCommandBuffer> cb, uint64_t *times) {
    if (times && cb.status == MTLCommandBufferStatusCompleted && cb.GPUStartTime > 0) {
        times[0] = cb.GPUStartTime * 1e9;
        times[1] = cb.GPUEndTime * 1e9;
    }
}

void ob_metal_release_draw(void *command, uint64_t *times) {
    id<MTLCommandBuffer> cb = CFBridgingRelease(command);
    interval(cb, times);
}

void ob_metal_destroy(void *objects) { (void)CFBridgingRelease(objects); }

void ob_metal_stage(void *objects, const uint16_t *changed, size_t offset, size_t bytes) {
    NSArray *resources = (__bridge NSArray *)objects;
    id<MTLBuffer> buffer = resources[1];
    memcpy((uint8_t *)buffer.contents + offset, changed, bytes);
}

// Start the copies of [source, destination, size] in bytes and then the passes,
// after all earlier work on the queue. Return the command buffer, or NULL if
// nothing started. Serial encoders order the passes on the tracked buffer.
void *ob_metal_submit_gs(void *objects, const uint32_t (*copies)[3], size_t copyCount, const uint32_t (*passes)[4], size_t passCount) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        ObRecording *group = resources.lastObject;
        id<MTLBuffer> buffer = resources[1];
        id<MTLCommandQueue> queue = resources[3];
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        if (!cb || !group.gsDraw) return NULL;
        if (copyCount) {
            id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
            if (!blit) return NULL;
            for (size_t i = 0; i < copyCount; ++i)
                [blit copyFromBuffer:buffer sourceOffset:copies[i][0] toBuffer:buffer destinationOffset:copies[i][1] size:copies[i][2]];
            [blit endEncoding];
        }
        for (size_t pass = 0; pass < passCount; ++pass) {
            const uint32_t *info = passes[pass];
            uint32_t rawX = info[3] & 65535;
            bool uploadPass = (rawX & 32768u) != 0;
            MTLSize tiles = MTLSizeMake(rawX & (uploadPass ? 32767u : 16383u), info[3] >> 16, 1);
            if (!tiles.width || !tiles.height) continue;
            id<MTLComputePipelineState> pipelines[2] = {uploadPass ? group.gsUpload : group.gsBin, group.gsDraw};
            MTLSize lanes[2] = {MTLSizeMake(uploadPass ? 64 : 32, 1, 1), group.gsDrawGroup};
            for (unsigned stage = 0; stage < (uploadPass ? 1u : 2u); ++stage) {
                id<MTLComputeCommandEncoder> draw = [cb computeCommandEncoder];
                if (!draw) return NULL;
                [draw setComputePipelineState:pipelines[stage]];
                [draw setBuffer:buffer offset:0 atIndex:0];
                [draw setBytes:info length:4 * sizeof(uint32_t) atIndex:1];
                [draw dispatchThreadgroups:tiles threadsPerThreadgroup:lanes[stage]];
                [draw endEncoding];
            }
        }
        if (group.gsTiming) {
            __weak ObRecording *weak = group;
            [cb addCompletedHandler:^(id<MTLCommandBuffer> done) {
                ObRecording *owner = weak;
                if (!owner || done.GPUStartTime <= 0) return;
                double nanos = (done.GPUEndTime - done.GPUStartTime) * 1e9;
                atomic_fetch_add(&owner->gsNanos, (uint64_t)nanos);
                atomic_fetch_add(&owner->gsBuffers, 1);
            }];
        }
        [cb commit];
        return (__bridge_retained void *)cb;
    }
}

void ob_metal_gs_timing(void *objects, bool enable) {
    NSArray *resources = (__bridge NSArray *)objects;
    ObRecording *group = resources.lastObject;
    group.gsTiming = enable;
}

// Device nanoseconds and command buffers completed since the last call.
void ob_metal_take_gs_time(void *objects, uint64_t out[2]) {
    NSArray *resources = (__bridge NSArray *)objects;
    ObRecording *group = resources.lastObject;
    out[0] = atomic_exchange(&group->gsNanos, 0);
    out[1] = atomic_exchange(&group->gsBuffers, 0);
}

bool ob_metal_encode(void *objects, const uint32_t display[12], void *command, void *target, void **timingCommand) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLRenderPipelineState> pipeline = resources[0];
        id<MTLCommandBuffer> cb = (__bridge id<MTLCommandBuffer>)command;
        id<MTLTexture> texture = (__bridge id<MTLTexture>)target;
        if (!cb || !texture || cb.device != pipeline.device || texture.device != pipeline.device ||
            texture.pixelFormat != MTLPixelFormatBGRA8Unorm) return false;
        ObRecording *group = resources.lastObject;
        if (group.pair && (texture.usage & MTLTextureUsageShaderWrite)) {
            id<MTLComputeCommandEncoder> compute = [cb computeCommandEncoder];
            if (!compute) return false;
            [compute setComputePipelineState:group.pair];
            [compute setBuffer:resources[1] offset:0 atIndex:0];
            [compute setBytes:display length:12 * sizeof(uint32_t) atIndex:1];
            [compute setTexture:texture atIndex:2];
            NSUInteger skip = display[2] ? 0 : display[0] & 1;
            [compute dispatchThreadgroups:MTLSizeMake((texture.width + skip + 15)/16, (texture.height + 7)/8, 1)
                    threadsPerThreadgroup:MTLSizeMake(8,8,1)];
            [compute endEncoding];
            if (timingCommand) *timingCommand = (__bridge_retained void *)cb;
            return true;
        }
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderCommandEncoder> encoder = [cb renderCommandEncoderWithDescriptor:pass];
        if (!encoder) return false;
        [encoder setRenderPipelineState:pipeline];
        [encoder setFragmentBuffer:resources[1] offset:0 atIndex:0];
        [encoder setFragmentBytes:display length:12 * sizeof(uint32_t) atIndex:1];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [encoder endEncoding];
        if (timingCommand) *timingCommand = (__bridge_retained void *)cb;
        return true;
    }
}

// The frontend owns submission. Sample its command only if it already completed.
double ob_metal_finished_duration(void *command) {
    id<MTLCommandBuffer> cb = CFBridgingRelease(command);
    return cb.status == MTLCommandBufferStatusCompleted && cb.GPUStartTime > 0
        ? cb.GPUEndTime - cb.GPUStartTime : 0;
}

// Matches MetalUpload in metal.rs. The first offset addresses the retired
// input slot, the second the same range in the CPU mirror and GPU VRAM.
typedef struct {
    const uint16_t *source;
    size_t count;
    uint32_t regions[][3];
} MetalUpload;

static bool encodeUpload(id<MTLCommandBuffer> cb, id<MTLBuffer> spans,
                         id<MTLBuffer> pixels, const MetalUpload *upload) {
    // Reject a malformed later range before recording even the first copy.
    for (size_t i = 0; i < upload->count; ++i) {
        const uint32_t *region = upload->regions[i];
        size_t src = region[0], dst = region[1], bytes = region[2];
        if (src > spans.length || bytes > spans.length - src ||
            dst > pixels.length || bytes > pixels.length - dst) return false;
    }
    id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
    if (!blit) return false;
    for (size_t i = 0; i < upload->count; ++i) {
        const uint32_t *region = upload->regions[i];
        size_t src = region[0], dst = region[1], bytes = region[2];
        memcpy((uint8_t *)spans.contents + src, (const uint8_t *)upload->source + dst, bytes);
        [blit copyFromBuffer:spans sourceOffset:src toBuffer:pixels destinationOffset:dst size:bytes];
    }
    [blit endEncoding];
    return true;
}

void *ob_metal_upload(void *objects, unsigned slot, const MetalUpload *upload) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLCommandBuffer> cb = nextPass(resources);
        if (!encodeUpload(cb, resources[4][slot], resources[1], upload)) return NULL;
        endPass(resources);
        return (__bridge_retained void *)cb;
    }
}

void *ob_metal_draw(void *objects, const void *batch, unsigned slot, bool seedCache, const size_t cacheGap[2], const size_t parts[3][2], uint32_t transferRows, bool copy, uint32_t drawGroups, size_t materialOffset, const uint32_t *timingGroups, const MetalUpload *upload, uint64_t *copyNanos) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLBuffer> pixels = resources[1], spans = resources[4][slot];
        uint64_t started = copyNanos ? clock_gettime_nsec_np(CLOCK_UPTIME_RAW) : 0;
        if (seedCache) {
            id<MTLBuffer> cache = resources[13];
            memcpy(cache.contents, (const uint8_t *)batch + cacheGap[0], cacheGap[1]-cacheGap[0]);
        }
        for (unsigned i = 0; i < 3; ++i) {
            size_t offset = parts[i][0], length = parts[i][1];
            if (offset > spans.length || length > spans.length - offset) return NULL;
            if (i==0 && cacheGap[1]) {
                memcpy(spans.contents,batch,cacheGap[0]);
                offset=cacheGap[1]; length=parts[0][1]-offset;
            }
            memcpy((uint8_t *)spans.contents + offset, (const uint8_t *)batch + offset, length);
        }
        if (copyNanos) *copyNanos = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) - started;
        id<MTLCommandBuffer> cb = nextPass(resources);
        // The tracked resources and the single V2 queue order this blit
        // after the preceding draw/scanout and before the new compute passes.
        if (upload && !encodeUpload(cb, spans, pixels, upload)) return NULL;
        ObRecording *group = resources.lastObject;
        id<MTLComputeCommandEncoder> (^beginPass)(void) = ^id<MTLComputeCommandEncoder>(void) {
            id<MTLComputeCommandEncoder> encoder = [cb computeCommandEncoder];
            if (!encoder) return nil;
            [encoder setBuffer:pixels offset:0 atIndex:0];
            [encoder setBuffer:spans offset:0 atIndex:1];
            if (drawGroups || timingGroups) [encoder setBuffer:spans offset:materialOffset atIndex:3];
            if (group.scratch) [encoder setBuffer:resources[12] offset:0 atIndex:4];
            if (group.cache) [encoder setBuffer:resources[13] offset:0 atIndex:5];
            return encoder;
        };
        id<MTLComputeCommandEncoder> encoder = beginPass();
        if (!encoder) return NULL;
        bool previous = false;
        for (unsigned i = 0; i < (timingGroups ? 4u : 1u); ++i) {
            uint32_t groups = timingGroups ? timingGroups[i] : (drawGroups ? drawGroups : transferRows);
            if (timingGroups && !groups) continue;
            if (previous) {
                if (@available(macOS 10.14, iOS 12.0, *)) {
                    [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers];
                } else {
                    [encoder endEncoding];
                    encoder = beginPass();
                    if (!encoder) return NULL;
                }
            }
            previous = true;
            NSUInteger pipeline = timingGroups ? 8u+i : (drawGroups ? 6 : (transferRows ? (copy ? 7 : 5) : 2));
            [encoder setComputePipelineState:resources[pipeline]];
            [encoder dispatchThreadgroups:MTLSizeMake(groups ? groups : 1,1,1)
                    threadsPerThreadgroup:MTLSizeMake((drawGroups || timingGroups) ? 32 : (transferRows ? 64 : 1),1,1)];
        }
        [encoder endEncoding];
        if (copyNanos) group.lastDraw = cb;
        endPass(resources);
        return (__bridge_retained void *)cb;
    }
}

bool ob_metal_wait(void *command, bool commit, uint64_t *times, bool *unfinished) {
    @autoreleasepool {
        id<MTLCommandBuffer> cb = CFBridgingRelease(command);
        if (cb.status == MTLCommandBufferStatusNotEnqueued) {
            if (!commit) return false;
            [cb commit];
        }
        if (unfinished) *unfinished = cb.status < MTLCommandBufferStatusCompleted;
        [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) return false;
        interval(cb, times);
        return true;
    }
}

const uint16_t *ob_metal_readback(void *objects, void *batch, size_t bytes, const size_t receipts[2], bool cacheSnapshot) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLBuffer> pixels = resources[1], spans = resources[4][0];
        if (bytes) memcpy(batch, spans.contents, bytes);
        if (receipts[1]) {
            id<MTLBuffer> source = cacheSnapshot ? resources[13] : spans;
            size_t offset = cacheSnapshot ? 0 : receipts[0];
            memcpy((uint8_t *)batch + receipts[0], (uint8_t *)source.contents + offset, receipts[1]);
        }
        return pixels.contents;
    }
}

const uint8_t *ob_metal_gs_vram(void *objects) {
    NSArray *resources = (__bridge NSArray *)objects;
    id<MTLBuffer> buffer = resources[1];
    return (const uint8_t *)buffer.contents;
}

bool ob_metal_available(void) {
    @autoreleasepool {
        return MTLCreateSystemDefaultDevice() != nil;
    }
}

// A frontend without a screen, for tests and benchmarks. It keeps the pictures
// that nobody has read with the queue, the one object that all calls share.
@interface ObPictures : NSObject
@property(nonatomic,strong) NSMutableArray<id<MTLTexture>> *targets;
@property(nonatomic,strong) NSMutableArray<id<MTLCommandBuffer>> *commands;
@property(nonatomic,strong) id<MTLTexture> spare;
@end
@implementation ObPictures
@end
static const char obPictures;

// A queue that no renderer knows, as a V1 frontend has.
void *ob_metal_headless_queue(void) {
    return (__bridge_retained void *)[MTLCreateSystemDefaultDevice() newCommandQueue];
}

bool ob_metal_headless_submit(uint32_t width, uint32_t height, void *borrowed,
                              bool (*encode)(void *, void *, void *), void *context) {
    @autoreleasepool {
        if (!width || width > 2560 || !height || height > 2048) return false;
        id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)borrowed;
        ObPictures *pictures = objc_getAssociatedObject(queue, &obPictures);
        if (!pictures) {
            pictures = [ObPictures new];
            pictures.targets = [NSMutableArray new];
            pictures.commands = [NSMutableArray new];
            objc_setAssociatedObject(queue, &obPictures, pictures, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        id<MTLTexture> target = pictures.spare;
        pictures.spare = nil;
        if (target.width != width || target.height != height) {
            MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                            width:width
                                                                                           height:height
                                                                                        mipmapped:NO];
            desc.storageMode = MTLStorageModeShared;
            desc.usage = MTLTextureUsageShaderWrite | MTLTextureUsageRenderTarget;
            target = [queue.device newTextureWithDescriptor:desc];
        }
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        if (!target || !cb || !encode(context, (__bridge void *)cb, (__bridge void *)target)) return false;
        [cb commit];
        [pictures.targets addObject:target];
        [pictures.commands addObject:cb];
        return true;
    }
}

// Wait for the oldest unread picture. Return its number of pixels, or zero if
// there is none or it has more than `capacity` pixels.
size_t ob_metal_headless_take(void *queue, uint32_t *pixels, size_t capacity) {
    @autoreleasepool {
        ObPictures *pictures = objc_getAssociatedObject((__bridge id)queue, &obPictures);
        id<MTLCommandBuffer> cb = pictures.commands.firstObject;
        id<MTLTexture> target = pictures.targets.firstObject;
        size_t count = target.width * target.height;
        if (!cb || count > capacity) return 0;
        [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) return 0;
        [target getBytes:pixels
             bytesPerRow:target.width * sizeof(uint32_t)
              fromRegion:MTLRegionMake2D(0, 0, target.width, target.height)
             mipmapLevel:0];
        for (size_t i = 0; i < count; ++i) pixels[i] |= 0xff000000u;
        [pictures.commands removeObjectAtIndex:0];
        [pictures.targets removeObjectAtIndex:0];
        pictures.spare = target;
        return count;
    }
}
