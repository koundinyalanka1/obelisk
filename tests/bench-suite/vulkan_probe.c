#include "upstream/libretro_vulkan.h"

#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

_Static_assert(RETRO_HW_RENDER_INTERFACE_VULKAN_VERSION == 5, "expected pinned Vulkan v5");
_Static_assert(RETRO_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_VULKAN_VERSION == 2, "expected pinned negotiation v2");

static const char *scenario = "startup";

static _Noreturn void die(const char *fmt, ...)
{
    va_list args;
    fprintf(stderr, "%s: ", scenario);
    va_start(args, fmt);
    vfprintf(stderr, fmt, args);
    va_end(args);
    fputc('\n', stderr);
    exit(EXIT_FAILURE);
}

static const char *vk_failure(VkResult result)
{
    switch (result) {
    case VK_ERROR_INCOMPATIBLE_DRIVER: return "no compatible ICD; check VK_DRIVER_FILES / VK_ICD_FILENAMES";
    case VK_ERROR_LAYER_NOT_PRESENT: return "validation layer not loadable; check VK_LAYER_PATH and LD_LIBRARY_PATH";
    case VK_ERROR_EXTENSION_NOT_PRESENT: return "required Vulkan extension unavailable";
    case VK_ERROR_FEATURE_NOT_PRESENT: return "requested device feature unavailable";
    case VK_ERROR_INITIALIZATION_FAILED: return "Vulkan initialization failed; check ICD and device access";
    case VK_ERROR_DEVICE_LOST: return "device lost";
    case VK_TIMEOUT: return "timed out waiting for submitted GPU work";
    default: return "Vulkan call failed";
    }
}

#define COUNT(a) (sizeof(a) / sizeof((a)[0]))
#define CHECK(expr) do { if (!(expr)) die("%s:%d: %s", __FILE__, __LINE__, #expr); } while (0)
#define VK(call) do { VkResult result_ = (call); if (result_ != VK_SUCCESS) \
    die("%s:%d: %s: VkResult %d (%s)", __FILE__, __LINE__, #call, (int)result_, vk_failure(result_)); } while (0)

static void *array(size_t count, size_t size)
{
    void *p = calloc(count ? count : 1, size);
    CHECK(p);
    return p;
}

static void layout(void)
{
#define F(field) offsetof(Layout, field)
#define ROW(name, ...) do { \
    typedef struct name Layout; \
    const size_t offsets[] = {__VA_ARGS__}; \
    printf("%s %zu %zu", #name, sizeof(Layout), _Alignof(Layout)); \
    for (size_t i = 0; i < COUNT(offsets); i++) printf(" %zu", offsets[i]); \
    putchar('\n'); \
} while (0)
    ROW(retro_hw_render_callback, F(context_type), F(context_reset), F(get_current_framebuffer), F(get_proc_address),
        F(depth), F(stencil), F(bottom_left_origin), F(version_major), F(version_minor), F(cache_context), F(context_destroy), F(debug_context));
    ROW(retro_hw_render_interface, F(interface_type), F(interface_version));
    ROW(retro_hw_render_context_negotiation_interface, F(interface_type), F(interface_version));
    ROW(retro_vulkan_context, F(gpu), F(device), F(queue), F(queue_family_index), F(presentation_queue), F(presentation_queue_family_index));
    ROW(retro_vulkan_image, F(image_view), F(image_layout), F(create_info));
    ROW(retro_hw_render_context_negotiation_interface_vulkan, F(interface_type), F(interface_version), F(get_application_info),
        F(create_device), F(destroy_device), F(create_instance), F(create_device2));
    ROW(retro_hw_render_interface_vulkan, F(interface_type), F(interface_version), F(handle), F(instance), F(gpu), F(device),
        F(get_device_proc_addr), F(get_instance_proc_addr), F(queue), F(queue_index), F(set_image), F(get_sync_index),
        F(get_sync_index_mask), F(set_command_buffers), F(wait_sync_index), F(lock_queue), F(unlock_queue), F(set_signal_semaphore));
    ROW(retro_variable, F(key), F(value));
#undef ROW
#undef F
}

#define EXPORTS(X) X(retro_api_version) X(retro_set_environment) X(retro_set_video_refresh) X(retro_set_audio_sample) \
    X(retro_set_audio_sample_batch) X(retro_set_input_poll) X(retro_set_input_state) X(retro_init) X(retro_load_game) \
    X(retro_reset) X(retro_run) X(retro_unload_game) X(retro_deinit)
#define DECLARE(name) __typeof__(&name) name;
static struct { EXPORTS(DECLARE) } core;
#undef DECLARE

static void *load_core(const char *path)
{
    void *lib = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    if (!lib)
        die("dlopen(%s): %s", path, dlerror());
#define RESOLVE(name) do { \
    core.name = (__typeof__(&name))dlsym(lib, #name); \
    if (!core.name) die("dlsym(%s): %s", #name, dlerror()); \
} while (0);
    EXPORTS(RESOLVE)
#undef RESOLVE
    CHECK(core.retro_api_version() == RETRO_API_VERSION);
    return lib;
}

#include "vk_probe_device.h"
#include "vk_probe_frames.h"

enum negotiation { V2, LEGACY_V1, UNSUPPORTED, REFUSE_SET, REFUSE_WRAPPER };
enum service { V5, V4, NO_INTERFACE, REFUSE_HW, REFUSE_BOTH };
struct test_case {
    const char *label, *option;
    enum negotiation negotiation;
    enum service service;
    bool recreate;
};

static const char local_msg[] = "Obelisk Vulkan: local";
static const char subpass_msg[] = "Obelisk Vulkan: subpass";
static const char copy_msg[] = "Obelisk Vulkan: copy";
static bool untested_local;
static struct {
    const struct test_case *test;
    struct retro_hw_render_callback hw;
    struct retro_hw_render_context_negotiation_interface_vulkan neg;
    const char *expected_msg;
    bool has_neg, no_game, xrgb, offered_hw, rejected_neg, queried_preference, queried_support;
    unsigned get_iface, get_option;
} fe;

static uintptr_t RETRO_CALLCONV framebuffer(void) { return 0; }
static retro_proc_address_t RETRO_CALLCONV get_proc(const char *name)
{
    return (retro_proc_address_t)vkGetInstanceProcAddr(gpu.instance, name);
}

static bool RETRO_CALLCONV environment(unsigned cmd, void *data)
{
    switch (cmd) {
    case RETRO_ENVIRONMENT_SET_SUPPORT_NO_GAME:
        CHECK(data);
        fe.no_game = *(const bool *)data;
        return true;
    case RETRO_ENVIRONMENT_GET_PREFERRED_HW_RENDER:
        CHECK(data);
        fe.queried_preference = true;
        *(enum retro_hw_context_type *)data = RETRO_HW_CONTEXT_VULKAN;
        return fe.test->negotiation != LEGACY_V1;
    case RETRO_ENVIRONMENT_SET_PIXEL_FORMAT:
        CHECK(data);
        if (*(const enum retro_pixel_format *)data != RETRO_PIXEL_FORMAT_XRGB8888)
            return false;
        fe.xrgb = true;
        return fe.test->service != REFUSE_BOTH;
    case RETRO_ENVIRONMENT_GET_CAN_DUPE:
        CHECK(data);
        *(bool *)data = true;
        return true;
    case RETRO_ENVIRONMENT_GET_CORE_OPTIONS_VERSION:
        CHECK(data);
        *(unsigned *)data = 0;
        return true;
    case RETRO_ENVIRONMENT_SET_VARIABLES:
        return true;
    case RETRO_ENVIRONMENT_GET_VARIABLE_UPDATE:
        CHECK(data);
        *(bool *)data = false;
        return true;
    case RETRO_ENVIRONMENT_GET_VARIABLE: {
        struct retro_variable *variable = data;
        if (variable) {
            variable->value = NULL;
            if (variable->key && strcmp(variable->key, "obelisk_vk_feedback") == 0) {
                variable->value = fe.test->option;
                fe.get_option++;
            }
        }
        return true;
    }
    case RETRO_ENVIRONMENT_SET_HW_RENDER: {
        struct retro_hw_render_callback *hw = data;
        if (!hw || hw->context_type != RETRO_HW_CONTEXT_VULKAN)
            return false;
        fe.offered_hw = true;
        if (fe.test->service == REFUSE_HW || fe.test->service == REFUSE_BOTH)
            return false;
        CHECK(!display.hw_accepted && hw->context_reset && hw->context_destroy);
        hw->get_current_framebuffer = framebuffer;
        hw->get_proc_address = get_proc;
        fe.hw = *hw;
        display.hw_accepted = true;
        return true;
    }
    case RETRO_ENVIRONMENT_GET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_SUPPORT: {
        struct retro_hw_render_context_negotiation_interface *support = data;
        if (!support)
            return false;
        fe.queried_support = true;
        if (fe.test->negotiation == LEGACY_V1)
            return false;
        support->interface_version = (support->interface_type == RETRO_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_VULKAN &&
            fe.test->negotiation != UNSUPPORTED) ? RETRO_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_VULKAN_VERSION : 0;
        return true;
    }
    case RETRO_ENVIRONMENT_SET_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE: {
        const struct retro_hw_render_context_negotiation_interface *neg = data;
        if (!neg || neg->interface_type != RETRO_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_VULKAN)
            return false;
        if (fe.test->negotiation == REFUSE_SET || fe.test->negotiation == UNSUPPORTED) {
            fe.rejected_neg = true;
            return false;
        }
        bool v1 = fe.test->negotiation == LEGACY_V1 || strcmp(fe.test->option, "subpass") == 0 || strcmp(fe.test->option, "copy") == 0;
        CHECK(!fe.has_neg && neg->interface_version == (v1 ? 1 : RETRO_HW_RENDER_CONTEXT_NEGOTIATION_INTERFACE_VULKAN_VERSION));
        memcpy(&fe.neg, data, v1 ? offsetof(struct retro_hw_render_context_negotiation_interface_vulkan, create_instance) : sizeof(fe.neg));
        CHECK(fe.neg.get_application_info && (!v1 || !fe.neg.create_device));
        fe.has_neg = true;
        return true;
    }
    case RETRO_ENVIRONMENT_GET_HW_RENDER_INTERFACE:
        if (!data || !display.live)
            return false;
        fe.get_iface++;
        if (fe.test->service == NO_INTERFACE)
            return false;
        *(const struct retro_hw_render_interface **)data = (const struct retro_hw_render_interface *)&display.iface;
        return true;
    case RETRO_ENVIRONMENT_SET_MESSAGE: {
        const struct retro_message *msg = data;
        CHECK(msg && msg->msg);
        if (strcmp(msg->msg, local_msg) == 0 || strcmp(msg->msg, subpass_msg) == 0 || strcmp(msg->msg, copy_msg) == 0) {
            if (!fe.expected_msg || strcmp(fe.expected_msg, msg->msg) != 0)
                die("unexpected ready message '%s' (expected %s)", msg->msg, fe.expected_msg ? fe.expected_msg : "no ready path");
            CHECK(display.live && msg->frames);
            display.ready = true;
        }
        printf("%s: SET_MESSAGE: %s\n", scenario, msg->msg);
        return true;
    }
    default:
        return false;
    }
}

static void RETRO_CALLCONV sample(int16_t l, int16_t r) { (void)l; (void)r; }
static size_t RETRO_CALLCONV batch(const int16_t *p, size_t n) { (void)p; return n; }
static void RETRO_CALLCONV poll_input(void) {}
static int16_t RETRO_CALLCONV input(unsigned port, unsigned device, unsigned index, unsigned id)
{
    (void)port; (void)device; (void)index; (void)id;
    return 0;
}

static const char *expected_message(const struct test_case *test)
{
    if (test->service != V5)
        return NULL;
    bool local = test->negotiation == V2 && gpu.local_supported;
    if (strcmp(test->option, "copy") == 0)
        return copy_msg;
    if (strcmp(test->option, "subpass") == 0)
        return subpass_msg;
    if (local && !gpu.local_enabled)
        die("T1 is physically supported but the v2 request did not enable the required device extensions/features");
    if (strcmp(test->option, "auto") == 0)
        return local ? local_msg : subpass_msg;
    CHECK(strcmp(test->option, "local") == 0);
    return local ? local_msg : NULL;
}

static void exercise_context(const struct test_case *test, unsigned cycle)
{
    static const unsigned indices[][5] = {{1, 5, 1, 1, 5}, {31, 2, 6, 31, 2}};
    const unsigned *sequence = indices[cycle];
    uint32_t mask = 0;
    for (size_t i = 0; i < COUNT(indices[0]); i++)
        mask |= UINT32_C(1) << sequence[i];
    open_device(fe.has_neg ? &fe.neg : NULL, test->negotiation == REFUSE_WRAPPER);
    if (test->negotiation == V2 && strcmp(test->option, "local") == 0 && !gpu.local_supported)
        untested_local = true;
    if (test->negotiation == REFUSE_WRAPPER && !gpu.wrapped) {
        CHECK(!gpu.local_supported);
        puts("v2 wrapper refusal injection UNTESTED: core declined this GPU before invoking the wrapper; testing its default-device fallback.");
    }
    if (fe.has_neg && fe.neg.interface_version == 1)
        CHECK(!gpu.wrapped && !gpu.local_enabled);
    if (test->negotiation != V2)
        CHECK(!gpu.local_enabled);
    create_display(mask, test->service == V4);
    fe.expected_msg = expected_message(test);
    fe.get_iface = 0;
    fe.hw.context_reset();
    enum frame_kind kind = fe.expected_msg ? HARDWARE : NO_IMAGE;
    for (size_t i = 0; i < COUNT(indices[0]); i++) {
        if (i == 2)
            core.retro_reset();
        run_frame(kind, sequence[i]);
    }
    CHECK(fe.get_iface && (!fe.expected_msg || display.mask_queries));
    if (test->service == V5)
        CHECK(fe.get_option);
    drain();
    VK(vkDeviceWaitIdle(gpu.device));
    if (fe.expected_msg)
        CHECK(display.ready && display.checked == COUNT(indices[0]));
    else
        CHECK(!display.ready && !display.checked);
    printf("%s: sync-mask=0x%08x checked=%u tier=%s\n", scenario, mask, display.checked,
           fe.expected_msg ? fe.expected_msg : "none (no fabricated frame)");
    if (cycle == 1) {
        display.mask &= ~(UINT32_C(1) << sequence[1]);
        run_frame(kind, sequence[0]);
        run_frame(kind, sequence[2]);
        drain();
         CHECK(display.checked == (fe.expected_msg ? COUNT(indices[0]) + 2 : 0));
         printf("%s: device-idle mask change to 0x%08x; %s\n", scenario, display.mask,
             fe.expected_msg ? "both remaining indices verified" : "no fabricated frame");
    }
    fe.expected_msg = NULL;
    fe.hw.context_destroy();
    destroy_display();
    close_device();
    run_frame(NO_IMAGE, 0);
}

static void session(const struct test_case *test)
{
    scenario = test->label;
    fe = (__typeof__(fe)){.test = test};
    display = (__typeof__(display)){0};
    core.retro_set_environment(environment);
    core.retro_set_video_refresh(video);
    core.retro_set_audio_sample(sample);
    core.retro_set_audio_sample_batch(batch);
    core.retro_set_input_poll(poll_input);
    core.retro_set_input_state(input);
    core.retro_init();
    CHECK(fe.no_game);
    bool loaded = core.retro_load_game(NULL);
    if (test->service == REFUSE_BOTH) {
        CHECK(!loaded && fe.offered_hw && !display.hw_accepted && fe.xrgb);
        run_frame(NO_IMAGE, 0);
    } else if (test->service == REFUSE_HW) {
        CHECK(loaded && fe.offered_hw && !display.hw_accepted && fe.xrgb);
        run_frame(SOFTWARE, 0);
        core.retro_reset();
        run_frame(SOFTWARE, 0);
    } else {
        CHECK(loaded && display.hw_accepted);
        if (test->negotiation == V2 || test->negotiation == LEGACY_V1 || test->negotiation == REFUSE_WRAPPER)
            CHECK(fe.has_neg);
        if (test->negotiation == LEGACY_V1)
            CHECK(fe.queried_preference && fe.queried_support);
        if (test->negotiation == REFUSE_SET)
            CHECK(fe.rejected_neg && !fe.has_neg);
        run_frame(NO_IMAGE, 0);
        exercise_context(test, 0);
        if (test->recreate)
            exercise_context(test, 1);
    }
    if (loaded)
        core.retro_unload_game();
    run_frame(NO_IMAGE, 0);
    core.retro_deinit();
    printf("%s: PASS\n", scenario);
}

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "--layout") == 0) {
        layout();
        return EXIT_SUCCESS;
    }
    if (argc != 2 && argc != 3)
        die("usage: %s --layout | CORE-LIBRARY [DEVICE_INDEX]", argv[0]);
    if (argc == 3) {
        char *end;
        errno = 0;
        unsigned long n = strtoul(argv[2], &end, 10);
        CHECK(!errno && argv[2][0] >= '0' && argv[2][0] <= '9' && !*end && n <= UINT32_MAX);
        device_index = (unsigned)n;
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    require_validation();
    void *library = load_core(argv[1]);
    const struct test_case tests[] = {
        {"HW-refused/software oracle", "auto", UNSUPPORTED, REFUSE_HW, false},
        {"v2/auto", "auto", V2, V5, true},
        {"v2/forced-local", "local", V2, V5, true},
        {"v2-capable/v1-forced-subpass", "subpass", V2, V5, true},
        {"v2-capable/v1-forced-copy", "copy", V2, V5, true},
        {"legacy-v1/auto", "auto", LEGACY_V1, V5, false},
        {"default-device/auto", "auto", UNSUPPORTED, V5, false},
        {"default-device/forced-local", "local", UNSUPPORTED, V5, true},
        {"negotiation-refused/auto", "auto", REFUSE_SET, V5, false},
        {"negotiation-refused/forced-local", "local", REFUSE_SET, V5, false},
        {"device-wrapper-refused/auto", "auto", REFUSE_WRAPPER, V5, false},
        {"device-wrapper-refused/forced-local", "local", REFUSE_WRAPPER, V5, false},
        {"wrong-HW-version", "auto", UNSUPPORTED, V4, false},
        {"HW-interface-unavailable", "auto", UNSUPPORTED, NO_INTERFACE, false},
        {"HW-and-software-refused", "auto", UNSUPPORTED, REFUSE_BOTH, false},
    };
    for (size_t i = 0; i < COUNT(tests); i++)
        session(&tests[i]);
    CHECK(dlclose(library) == 0 && !atomic_load(&validation_errors));
    puts("Mandatory Vulkan checks passed; Khronos validation + synchronization validation: 0 errors.");
    if (untested_local) {
        puts("T1/local positive path UNTESTED: selected device lacks the complete Vulkan 1.1 KHR local-read route; forced refusal checked.");
        return 77;
    }
    puts("T1/local, T2/subpass and T3/copy images verified. No mobile performance or tile-residency result.");
    return EXIT_SUCCESS;
}
