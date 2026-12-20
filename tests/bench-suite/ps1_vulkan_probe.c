// Test frontend for the release core. The only readback is here, after the
// core hands the standard Libretro interface its finished Vulkan image.
#include "libretro_vulkan.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#define CHECK(x) do { if (!(x)) { fprintf(stderr,"Vulkan probe line %d: %s\n",__LINE__,#x); abort(); } } while(0)
#define VK(call) do { VkResult r=(call); if(r!=VK_SUCCESS) { fprintf(stderr,"%s: VkResult %d\n",#call,r); abort(); } } while(0)
#include "vk_readback.h"

static struct retro_hw_render_interface_vulkan api;
static struct retro_vulkan_image image;
static struct retro_hw_render_callback hw;
static VkCommandPool pool;
static VkCommandBuffer cmd;
static VkBuffer buffer;
static VkDeviceMemory memory;
static void *mapped;
static uint32_t pixels[1024*624];
static retro_video_refresh_t oracle;
static unsigned frames;
static bool locked;
static bool reject_next;
static VkFence rejected;

void probe_vk_reject_next(void) { reject_next=true; rejected=VK_NULL_HANDLE; }
bool probe_vk_rejected(void) { return rejected!=VK_NULL_HANDLE; }

static VKAPI_ATTR VkResult VKAPI_CALL submit_once(VkQueue queue, uint32_t count,
                                                  const VkSubmitInfo *info, VkFence fence) {
    if (reject_next) {
        CHECK(locked && fence);
        reject_next=false;
        rejected=fence;
        return VK_ERROR_OUT_OF_HOST_MEMORY;
    }
    return vkQueueSubmit(queue,count,info,fence);
}

static VKAPI_ATTR VkResult VKAPI_CALL checked_wait(VkDevice device, uint32_t count,
                                                    const VkFence *fences, VkBool32 all, uint64_t timeout) {
    for (uint32_t i=0;i<count;i++) CHECK(fences[i]!=rejected);
    return vkWaitForFences(device,count,fences,all,timeout);
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL device_fn(VkDevice device, const char *name) {
    if (!strcmp(name,"vkQueueSubmit")) return (PFN_vkVoidFunction)submit_once;
    if (!strcmp(name,"vkWaitForFences")) return (PFN_vkVoidFunction)checked_wait;
    return vkGetDeviceProcAddr(device,name);
}

static void lock(void *ctx) { (void)ctx; CHECK(!locked); locked=true; }
static void unlock(void *ctx) { (void)ctx; CHECK(locked); locked=false; }
static uint32_t index_fn(void *ctx) { (void)ctx; return frames % 2 ? 3 : 1; }
static uint32_t mask(void *ctx) { (void)ctx; return 10; }
static void wait_slot(void *ctx) { (void)ctx; VK(vkQueueWaitIdle(api.queue)); }
static void set_image(void *ctx,const struct retro_vulkan_image *im,uint32_t n,const VkSemaphore *sems,uint32_t family) {
    (void)ctx; CHECK(im && !n && !sems && family==VK_QUEUE_FAMILY_IGNORED); image=*im;
}
static void commands(void *ctx,uint32_t n,const VkCommandBuffer *buffers) {
    (void)ctx; CHECK(!n && !buffers);
}
static void close_probe(void) {
    vkUnmapMemory(api.device,memory);
    vkDestroyBuffer(api.device,buffer,NULL);
    vkFreeMemory(api.device,memory,NULL);
    vkDestroyCommandPool(api.device,pool,NULL);
    vkDestroyDevice(api.device,NULL);
    vkDestroyInstance(api.instance,NULL);
}
static void open_probe(void) {
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_1};
    VkInstanceCreateInfo create={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app};
#ifdef __APPLE__
    uint32_t count=0;
    VK(vkEnumerateInstanceExtensionProperties(NULL,&count,NULL));
    VkExtensionProperties *ext=calloc(count,sizeof(*ext));
    CHECK(ext);
    VK(vkEnumerateInstanceExtensionProperties(NULL,&count,ext));
    const char *portability="VK_KHR_portability_enumeration";
    for (uint32_t i=0;i<count;i++) if(!strcmp(ext[i].extensionName,portability)) {
        create.flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR;
        create.enabledExtensionCount=1; create.ppEnabledExtensionNames=&portability;
    }
    free(ext);
#endif
    VK(vkCreateInstance(&create,NULL,&api.instance));
    uint32_t n=1;
    VkResult enumerated=vkEnumeratePhysicalDevices(api.instance,&n,&api.gpu);
    CHECK(n && (enumerated==VK_SUCCESS || enumerated==VK_INCOMPLETE));
    uint32_t families=0;
    vkGetPhysicalDeviceQueueFamilyProperties(api.gpu,&families,NULL);
    VkQueueFamilyProperties *q=calloc(families,sizeof(*q)); CHECK(q);
    vkGetPhysicalDeviceQueueFamilyProperties(api.gpu,&families,q);
    uint32_t family=0;
    for (;family<families;family++) if ((q[family].queueFlags & (VK_QUEUE_GRAPHICS_BIT|VK_QUEUE_COMPUTE_BIT))==(VK_QUEUE_GRAPHICS_BIT|VK_QUEUE_COMPUTE_BIT)) break;
    CHECK(family<families); free(q);
    float priority=1;
    VkDeviceQueueCreateInfo queue={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo dev={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,.pQueueCreateInfos=&queue};
    uint32_t extensions=0;
    VK(vkEnumerateDeviceExtensionProperties(api.gpu,NULL,&extensions,NULL));
    VkExtensionProperties *props=calloc(extensions,sizeof(*props)); CHECK(props || !extensions);
    VK(vkEnumerateDeviceExtensionProperties(api.gpu,NULL,&extensions,props));
    const char *subset="VK_KHR_portability_subset";
    for(uint32_t i=0;i<extensions;i++) if(!strcmp(props[i].extensionName,subset)) {dev.enabledExtensionCount=1;dev.ppEnabledExtensionNames=&subset;}
    free(props);
    VK(vkCreateDevice(api.gpu,&dev,NULL,&api.device));
    api.queue_index=family;
    vkGetDeviceQueue(api.device,family,0,&api.queue);
    api.interface_type=RETRO_HW_RENDER_INTERFACE_VULKAN;
    api.interface_version=RETRO_HW_RENDER_INTERFACE_VULKAN_VERSION;
    api.get_instance_proc_addr=vkGetInstanceProcAddr; api.get_device_proc_addr=vkGetDeviceProcAddr;
    if (getenv("OBELISK_PROBE_REJECT_SUBMIT")) api.get_device_proc_addr=device_fn;
    api.lock_queue=lock; api.unlock_queue=unlock; api.wait_sync_index=wait_slot;
    api.get_sync_index=index_fn; api.get_sync_index_mask=mask; api.set_image=set_image; api.set_command_buffers=commands;
    VkCommandPoolCreateInfo pc={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=family,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
    VK(vkCreateCommandPool(api.device,&pc,NULL,&pool));
    VkCommandBufferAllocateInfo ac={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=pool,.commandBufferCount=1,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY};
    VK(vkAllocateCommandBuffers(api.device,&ac,&cmd));
    VkBufferCreateInfo bc={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=sizeof(pixels),.usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VK(vkCreateBuffer(api.device,&bc,NULL,&buffer));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(api.device,buffer,&req);
    VkPhysicalDeviceMemoryProperties mp; vkGetPhysicalDeviceMemoryProperties(api.gpu,&mp);
    uint32_t t=0;
    for(;t<mp.memoryTypeCount;t++) if((req.memoryTypeBits & (1u<<t)) && (mp.memoryTypes[t].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)) break;
    CHECK(t<mp.memoryTypeCount);
    VkMemoryAllocateInfo ma={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=t};
    VK(vkAllocateMemory(api.device,&ma,NULL,&memory)); VK(vkBindBufferMemory(api.device,buffer,memory,0));
    VK(vkMapMemory(api.device,memory,0,VK_WHOLE_SIZE,0,&mapped));
    atexit(close_probe);
}

bool probe_vk_context(void *data) {
    rejected=VK_NULL_HANDLE;
    hw=*(struct retro_hw_render_callback *)data;
    CHECK(hw.context_type==RETRO_HW_CONTEXT_VULKAN && hw.context_reset && hw.context_destroy);
    if(!api.device) open_probe();
    hw.context_reset();
    return true;
}
void probe_vk_recreate(void) {
    hw.context_destroy();
    hw.context_reset();
}
bool probe_vk_interface(void *data) {
    *(const struct retro_hw_render_interface_vulkan **)data=&api;
    return true;
}
static void check_frame(const void *data,unsigned w,unsigned h,size_t pitch) {
    if(data!=RETRO_HW_FRAME_BUFFER_VALID) {oracle(data,w,h,pitch);return;}
    CHECK(image.image_view && w && h && w<=1024 && h<=624 && !pitch);
    record_copy(cmd,buffer,&image,w,h);
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
    VK(vkQueueSubmit(api.queue,1,&submit,VK_NULL_HANDLE)); VK(vkQueueWaitIdle(api.queue));
    VkMappedMemoryRange range={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,.memory=memory,.size=VK_WHOLE_SIZE};
    VK(vkInvalidateMappedMemoryRanges(api.device,1,&range));
    const uint8_t *src=mapped;
    for(unsigned i=0;i<w*h;i++,src+=4) pixels[i]=((uint32_t)src[0]<<16)|((uint32_t)src[1]<<8)|src[2];
    frames++;
    // Recreate between two fields of the same emulated machine.
    if(frames==4) probe_vk_recreate();
    oracle(pixels,w,h,w*4);
}
retro_video_refresh_t probe_vk_oracle(retro_video_refresh_t cb) {oracle=cb; return cb ? check_frame : NULL;}
unsigned probe_vk_frames(void) {return frames;}
