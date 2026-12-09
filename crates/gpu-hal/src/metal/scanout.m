#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static id<MTLComputePipelineState> rasterPipeline(id<MTLDevice> device, const char *source, NSString *name) {
    id<MTLLibrary> library = [device newLibraryWithSource:@(source) options:nil error:NULL];
    id<MTLFunction> function = [library newFunctionWithName:name];
    return function ? [device newComputePipelineStateWithFunction:function error:NULL] : nil;
}

// The retained objects live until the session ends. A single staging buffer
// suffices because the frame sink waits for the command buffer to finish.
void *ob_metal_create(const char *source, const char *raster, const char *fill, const char *copy, const char *parallelDraw, size_t batchBytes) {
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
        id<MTLComputePipelineState> draw = rasterPipeline(device, raster, @"ps1_raster");
        id<MTLComputePipelineState> fillPipeline = rasterPipeline(device, fill, @"ps1_fill");
        id<MTLComputePipelineState> copyPipeline = rasterPipeline(device, copy, @"ps1_copy");
        id<MTLComputePipelineState> parallel = rasterPipeline(device, parallelDraw, @"ps1_draw");
        id<MTLCommandQueue> queue = [device newCommandQueue];
        id<MTLBuffer> batch = [device newBufferWithLength:batchBytes options:MTLResourceStorageModeShared];
        if (!pipeline || !vram || !draw || !queue || !batch || !fillPipeline || !copyPipeline || !parallel) return NULL;
        return (__bridge_retained void *)@[pipeline, vram, draw, queue, batch, fillPipeline, parallel, copyPipeline];
    }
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

void *ob_metal_draw(void *objects, const uint16_t *vram, const void *batch, size_t bytes, const size_t ranges[2], uint32_t transferRows, bool copy, uint32_t drawGroups, size_t materialOffset) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLBuffer> pixels = resources[1], spans = resources[4];
        id<MTLCommandQueue> queue = resources[3];
        if (bytes > spans.length) return NULL;
        memcpy((uint8_t *)pixels.contents + ranges[0], (uint8_t *)vram + ranges[0], ranges[1]);
        memcpy(spans.contents, batch, bytes);
        id<MTLCommandBuffer> cb = [queue commandBuffer];
        id<MTLComputeCommandEncoder> encoder = [cb computeCommandEncoder];
        if (!encoder) return NULL;
        uint32_t groups = drawGroups ? drawGroups : transferRows;
        [encoder setComputePipelineState:resources[drawGroups ? 6 : (transferRows ? (copy ? 7 : 5) : 2)]];
        [encoder setBuffer:pixels offset:0 atIndex:0];
        [encoder setBuffer:spans offset:0 atIndex:1];
        if (drawGroups) [encoder setBuffer:spans offset:materialOffset atIndex:3];
        [encoder dispatchThreadgroups:MTLSizeMake(groups ? groups : 1,1,1)
                threadsPerThreadgroup:MTLSizeMake(drawGroups ? 32 : (transferRows ? 64 : 1),1,1)];
        [encoder endEncoding];
        [cb commit];
        return (__bridge_retained void *)cb;
    }
}

bool ob_metal_wait(void *command, double *gpuSeconds) {
    @autoreleasepool {
        id<MTLCommandBuffer> cb = CFBridgingRelease(command);
        [cb waitUntilCompleted];
        if (cb.status != MTLCommandBufferStatusCompleted) return false;
        if (gpuSeconds && cb.GPUStartTime > 0) *gpuSeconds = cb.GPUEndTime - cb.GPUStartTime;
        return true;
    }
}

const uint16_t *ob_metal_readback(void *objects, void *batch, size_t bytes) {
    @autoreleasepool {
        NSArray *resources = (__bridge NSArray *)objects;
        id<MTLBuffer> pixels = resources[1], spans = resources[4];
        if (bytes) memcpy(batch, spans.contents, bytes);
        return pixels.contents;
    }
}
