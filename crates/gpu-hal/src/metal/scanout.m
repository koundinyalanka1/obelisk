#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static id<MTLComputePipelineState> rasterPipeline(id<MTLDevice> device, const char *source, NSString *name) {
    id<MTLLibrary> library = [device newLibraryWithSource:@(source) options:nil error:NULL];
    id<MTLFunction> function = [library newFunctionWithName:name];
    return function ? [device newComputePipelineStateWithFunction:function error:NULL] : nil;
}

// The session owns one input buffer per in-flight command buffer.
void *ob_metal_create(const char *source, const char *raster, const char *fill, const char *copy, const char *parallelDraw, size_t batchBytes, unsigned slotCount, const char *const *timing, const char *shufflePrefix, size_t scratchBytes) {
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) return NULL;
        NSError *error = nil;
        id<MTLLibrary> library = [device newLibraryWithSource:@(source) options:nil error:&error];
        if (!library) return NULL;
        MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
        desc.vertexFunction = [library newFunctionWithName:@"screen_vertex"];
        desc.fragmentFunction = [library newFunctionWithName:@"ps1_scanout"];
        desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
        id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:desc error:&error];
        id<MTLBuffer> vram = [device newBufferWithLength:1024 * 512 * 2 options:MTLResourceStorageModeShared];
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
                    if (@available(iOS 13.0, *)) {
                        if ([device supportsFamily:MTLGPUFamilyApple6])
                            pass = rasterPipeline(device, shufflePrefix, names[i]);
                    }
                }
                if (!pass) pass = rasterPipeline(device, timing[i], names[i]);
                if (!pass) return NULL;
                [resources addObject:pass];
            }
            id<MTLBuffer> scratch = [device newBufferWithLength:scratchBytes options:MTLResourceStorageModeShared];
            if (!scratch) return NULL;
            memset(scratch.contents, 0, scratchBytes);
            [resources addObject:scratch];
        }
        return (__bridge_retained void *)resources;
    }
}

// Borrow the same queue as the VRAM compute passes until submit returns.
void *ob_metal_queue(void *objects) {
    NSArray *resources = (__bridge NSArray *)objects;
    return (__bridge void *)resources[3];
}

void ob_metal_destroy(void *objects) { (void)CFBridgingRelease(objects); }

void ob_metal_stage(void *objects, const uint16_t *changed, size_t offset, size_t bytes) {
    NSArray *resources = (__bridge NSArray *)objects;
    id<MTLBuffer> buffer = resources[1];
    memcpy((uint8_t *)buffer.contents + offset, changed, bytes);
}

bool ob_metal_encode(void *objects, const uint32_t display[4], void *command, void *target, void **timingCommand) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLRenderPipelineState> pipeline = resources[0];
        id<MTLCommandBuffer> cb = (__bridge id<MTLCommandBuffer>)command;
        id<MTLTexture> texture = (__bridge id<MTLTexture>)target;
        if (!cb || !texture || cb.device != pipeline.device || texture.device != pipeline.device ||
            texture.pixelFormat != MTLPixelFormatBGRA8Unorm) return false;
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionDontCare;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderCommandEncoder> encoder = [cb renderCommandEncoderWithDescriptor:pass];
        if (!encoder) return false;
        [encoder setRenderPipelineState:pipeline];
        [encoder setFragmentBuffer:resources[1] offset:0 atIndex:0];
        [encoder setFragmentBytes:display length:4 * sizeof(uint32_t) atIndex:1];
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
    id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
    if (!blit) return false;
    for (size_t i = 0; i < upload->count; ++i) {
        const uint32_t *region = upload->regions[i];
        size_t src = region[0], dst = region[1], bytes = region[2];
        if (src + bytes > spans.length || dst + bytes > pixels.length) {
            [blit endEncoding];
            return false;
        }
        memcpy((uint8_t *)spans.contents + src, (const uint8_t *)upload->source + dst, bytes);
        [blit copyFromBuffer:spans sourceOffset:src toBuffer:pixels destinationOffset:dst size:bytes];
    }
    [blit endEncoding];
    return true;
}

void *ob_metal_upload(void *objects, unsigned slot, const MetalUpload *upload) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLCommandQueue> queue = resources[3];
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        if (!encodeUpload(cb, resources[4][slot], resources[1], upload)) return NULL;
        [cb commit];
        return (__bridge_retained void *)cb;
    }
}

void *ob_metal_draw(void *objects, const void *batch, unsigned slot, bool seedCache, const size_t cacheGap[2], const size_t parts[3][2], uint32_t transferRows, bool copy, uint32_t drawGroups, size_t materialOffset, const uint32_t *timingGroups, const MetalUpload *upload) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLBuffer> pixels = resources[1], spans = resources[4][slot];
        id<MTLCommandQueue> queue = resources[3];
        if (seedCache) {
            id<MTLBuffer> scratch = resources[12];
            memcpy(scratch.contents, (const uint8_t *)batch + cacheGap[0], cacheGap[1]-cacheGap[0]);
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
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        // The tracked resources and the single V2 queue order this blit
        // after the preceding draw/scanout and before the new compute passes.
        if (upload && !encodeUpload(cb, spans, pixels, upload)) return NULL;
        for (unsigned i = 0; i < (timingGroups ? 4u : 1u); ++i) {
            uint32_t groups = timingGroups ? timingGroups[i] : (drawGroups ? drawGroups : transferRows);
            if (timingGroups && !groups) continue;
            id<MTLComputeCommandEncoder> encoder = [cb computeCommandEncoder];
            if (!encoder) return NULL;
            NSUInteger pipeline = timingGroups ? 8u+i : (drawGroups ? 6 : (transferRows ? (copy ? 7 : 5) : 2));
            [encoder setComputePipelineState:resources[pipeline]];
            [encoder setBuffer:pixels offset:0 atIndex:0];
            [encoder setBuffer:spans offset:0 atIndex:1];
            if (drawGroups || timingGroups) [encoder setBuffer:spans offset:materialOffset atIndex:3];
            if (resources.count > 12) [encoder setBuffer:resources[12] offset:0 atIndex:4];
            [encoder dispatchThreadgroups:MTLSizeMake(groups ? groups : 1,1,1)
                    threadsPerThreadgroup:MTLSizeMake((drawGroups || timingGroups) ? 32 : (transferRows ? 64 : 1),1,1)];
            [encoder endEncoding];
        }
        [cb commit];
        return (__bridge_retained void *)cb;
    }
}

bool ob_metal_wait(void *command, double *gpuSeconds, bool *unfinished) {
    @autoreleasepool {
        id<MTLCommandBuffer> cb = CFBridgingRelease(command);
        if (unfinished) *unfinished = cb.status < MTLCommandBufferStatusCompleted;
        [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) return false;
        if (gpuSeconds && cb.GPUStartTime > 0) *gpuSeconds = cb.GPUEndTime - cb.GPUStartTime;
        return true;
    }
}

const uint16_t *ob_metal_readback(void *objects, void *batch, size_t bytes, const size_t receipts[2], bool cacheSnapshot) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLBuffer> pixels = resources[1], spans = resources[4][0];
        if (bytes) memcpy(batch, spans.contents, bytes);
        if (receipts[1]) {
            id<MTLBuffer> source = cacheSnapshot ? resources[12] : spans;
            size_t offset = cacheSnapshot ? 0 : receipts[0];
            memcpy((uint8_t *)batch + receipts[0], (uint8_t *)source.contents + offset, receipts[1]);
        }
        return pixels.contents;
    }
}
