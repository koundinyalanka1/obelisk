#define _FILE_OFFSET_BITS 64
#include "libretro.h"

#include <dlfcn.h>
#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

static void RETRO_CALLCONV trace_log(enum retro_log_level level, const char *fmt, ...) {
    (void)level;
    va_list args;
    va_start(args, fmt);
    vfprintf(stderr, fmt, args);
    va_end(args);
    fputc('\n', stderr);
}

#define ENTRY_POINTS(X) \
    X(retro_api_version) X(retro_get_system_info) X(retro_get_system_av_info) \
    X(retro_set_environment) X(retro_set_video_refresh) X(retro_set_audio_sample) \
    X(retro_set_audio_sample_batch) X(retro_set_input_poll) X(retro_set_input_state) \
    X(retro_init) X(retro_deinit) X(retro_set_controller_port_device) \
    X(retro_reset) X(retro_run) X(retro_serialize_size) X(retro_serialize) \
    X(retro_unserialize) X(retro_cheat_reset) X(retro_cheat_set) X(retro_load_game) \
    X(retro_load_game_special) X(retro_unload_game) X(retro_get_region) \
    X(retro_get_memory_data) X(retro_get_memory_size)

#define DECLARE(name) __typeof__(&name) name;
static struct { ENTRY_POINTS(DECLARE) } core;
#undef DECLARE

#ifdef OBELISK_METAL_PROBE
extern bool probe_get_metal(void *data);
extern void probe_metal_oracle(retro_video_refresh_t callback);
extern unsigned probe_metal_frames(void);
#endif

#ifdef OBELISK_VULKAN_PROBE
extern bool probe_vk_context(void *);
extern bool probe_vk_interface(void *);
extern retro_video_refresh_t probe_vk_oracle(retro_video_refresh_t);
extern unsigned probe_vk_frames(void);
extern void probe_vk_recreate(void);
extern void probe_vk_reject_next(void);
extern bool probe_vk_rejected(void);
#endif

static void set_video_callback(retro_video_refresh_t callback)
{
#ifdef OBELISK_METAL_PROBE
    probe_metal_oracle(callback);
#endif
#ifdef OBELISK_VULKAN_PROBE
    callback = probe_vk_oracle(callback);
#endif
    core.retro_set_video_refresh(callback);
}

static const char *scenario = "startup";
#define CHECK(expr) do { \
    if (!(expr)) { \
        fprintf(stderr, "%s:%d: %s: %s\n", __FILE__, __LINE__, scenario, #expr); \
        exit(EXIT_FAILURE); \
    } \
} while (0)

#include "vfs_probe.h"

#ifdef OBELISK_OPERATOR_VFS
/* Linked by frontends that run this probe with their own file provider. */
extern bool probe_operator_vfs(void *request);
static bool use_operator_vfs;
#endif

static void print_layout(void)
{
#define TYPE(t) #t, sizeof(struct t), _Alignof(struct t)
#define OFF(t, f) offsetof(struct t, f)
    printf("%s %zu %zu %zu %zu %zu %zu\n", TYPE(retro_game_info),
           OFF(retro_game_info, path), OFF(retro_game_info, data),
           OFF(retro_game_info, size), OFF(retro_game_info, meta));
    printf("%s %zu %zu %zu %zu %zu %zu %zu\n", TYPE(retro_system_info),
           OFF(retro_system_info, library_name), OFF(retro_system_info, library_version),
           OFF(retro_system_info, valid_extensions), OFF(retro_system_info, need_fullpath),
           OFF(retro_system_info, block_extract));
    printf("%s %zu %zu %zu %zu %zu %zu %zu\n", TYPE(retro_game_geometry),
           OFF(retro_game_geometry, base_width), OFF(retro_game_geometry, base_height),
           OFF(retro_game_geometry, max_width), OFF(retro_game_geometry, max_height),
           OFF(retro_game_geometry, aspect_ratio));
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_system_timing),
           OFF(retro_system_timing, fps), OFF(retro_system_timing, sample_rate));
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_system_av_info),
           OFF(retro_system_av_info, geometry), OFF(retro_system_av_info, timing));
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_vfs_interface_info),
           OFF(retro_vfs_interface_info, required_interface_version), OFF(retro_vfs_interface_info, iface));
#define VFS_OFF(f) OFF(retro_vfs_interface, f)
    printf("retro_vfs_interface_v1 %zu %zu", VFS_OFF(truncate), _Alignof(struct retro_vfs_interface));
    printf(" %zu %zu %zu %zu %zu %zu %zu %zu %zu %zu %zu\n", VFS_OFF(get_path),
           VFS_OFF(open), VFS_OFF(close), VFS_OFF(size), VFS_OFF(tell), VFS_OFF(seek),
           VFS_OFF(read), VFS_OFF(write), VFS_OFF(flush), VFS_OFF(remove), VFS_OFF(rename));
#undef VFS_OFF
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_message), OFF(retro_message, msg), OFF(retro_message, frames));
#define MEM_OFF(f) OFF(retro_memory_descriptor, f)
    printf("%s %zu %zu %zu %zu %zu %zu %zu %zu %zu %zu\n", TYPE(retro_memory_descriptor),
           MEM_OFF(flags), MEM_OFF(ptr), MEM_OFF(offset), MEM_OFF(start), MEM_OFF(select),
           MEM_OFF(disconnect), MEM_OFF(len), MEM_OFF(addrspace));
#undef MEM_OFF
#define DISK_OFF(f) OFF(retro_disk_control_callback, f)
    printf("%s %zu %zu %zu %zu %zu %zu %zu %zu %zu\n", TYPE(retro_disk_control_callback),
           DISK_OFF(set_eject_state), DISK_OFF(get_eject_state), DISK_OFF(get_image_index),
           DISK_OFF(set_image_index), DISK_OFF(get_num_images), DISK_OFF(replace_image_index),
           DISK_OFF(add_image_index));
#undef DISK_OFF
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_memory_map),
           OFF(retro_memory_map, descriptors), OFF(retro_memory_map, num_descriptors));
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_controller_description),
           OFF(retro_controller_description, desc), OFF(retro_controller_description, id));
    printf("%s %zu %zu %zu %zu\n", TYPE(retro_controller_info),
           OFF(retro_controller_info, types), OFF(retro_controller_info, num_types));
    printf("%s %zu %zu %zu %zu %zu %zu %zu\n", TYPE(retro_input_descriptor),
           OFF(retro_input_descriptor, port), OFF(retro_input_descriptor, device),
           OFF(retro_input_descriptor, index), OFF(retro_input_descriptor, id),
           OFF(retro_input_descriptor, description));
    printf("%s %zu %zu %zu\n", TYPE(retro_rumble_interface),
           OFF(retro_rumble_interface, set_rumble_state));
    printf("retro_device %u %u %u", RETRO_DEVICE_NONE, RETRO_DEVICE_JOYPAD, RETRO_DEVICE_TYPE_SHIFT);
    const unsigned joypad_ids[] = {
        RETRO_DEVICE_ID_JOYPAD_B, RETRO_DEVICE_ID_JOYPAD_Y, RETRO_DEVICE_ID_JOYPAD_SELECT,
        RETRO_DEVICE_ID_JOYPAD_START, RETRO_DEVICE_ID_JOYPAD_UP, RETRO_DEVICE_ID_JOYPAD_DOWN,
        RETRO_DEVICE_ID_JOYPAD_LEFT, RETRO_DEVICE_ID_JOYPAD_RIGHT, RETRO_DEVICE_ID_JOYPAD_A,
        RETRO_DEVICE_ID_JOYPAD_X, RETRO_DEVICE_ID_JOYPAD_L, RETRO_DEVICE_ID_JOYPAD_R,
        RETRO_DEVICE_ID_JOYPAD_L2, RETRO_DEVICE_ID_JOYPAD_R2, RETRO_DEVICE_ID_JOYPAD_L3,
        RETRO_DEVICE_ID_JOYPAD_R3,
    };
    for (size_t i = 0; i < sizeof(joypad_ids)/sizeof(joypad_ids[0]); ++i)
        printf(" %u", joypad_ids[i]);
    printf("\n");
    printf("retro_analog %u %u %u %u %u %u %u\n", RETRO_DEVICE_ANALOG,
           RETRO_DEVICE_INDEX_ANALOG_LEFT, RETRO_DEVICE_INDEX_ANALOG_RIGHT,
           RETRO_DEVICE_ID_ANALOG_X, RETRO_DEVICE_ID_ANALOG_Y,
           (unsigned)RETRO_RUMBLE_STRONG, (unsigned)RETRO_RUMBLE_WEAK);
    printf("retro_environment %u %u %u\n", RETRO_ENVIRONMENT_SET_INPUT_DESCRIPTORS,
           RETRO_ENVIRONMENT_GET_RUMBLE_INTERFACE, RETRO_ENVIRONMENT_SET_CONTROLLER_INFO);
    printf("retro_memory %u %u\n", RETRO_MEMORY_SAVE_RAM, RETRO_MEMORY_SYSTEM_RAM);
#undef OFF
#undef TYPE
}

static void *load_symbol(void *handle, const char *name)
{
    dlerror();
    void *symbol = dlsym(handle, name);
    const char *error = dlerror();
    if (error || !symbol) {
        fprintf(stderr, "%s: %s\n", name, error ? error : "null entry point");
        exit(EXIT_FAILURE);
    }
    return symbol;
}

static const char ps1_message[] = "PS1 disc identified; a frontend system directory with compatible firmware is required.";
static const char ps2_message[] = "PS2 disc identified. A frontend system directory with a compatible 4 MiB ROM0 is required.";
static const char ps1_break_message[] = "PS1 halted: exception 9 at guest PC 0x80010000.";
enum { PS1_RAM_SIZE = 2 * 1024 * 1024 };

static struct frontend {
    bool allow_no_game, allow_xrgb, batch;
    bool setting_environment, advertised_no_game, requested_xrgb, input_queried, idle_run, requested_vfs;
    const char *expected_message;
    unsigned messages, option_sets, bios_queries, dir_queries;
    bool vk_option;
    const char *system_dir, *bios, *ps2_bios, *no_game, *incomplete_disc;
    struct retro_disk_control_callback disks;
    char firmware_message[512];
    bool may_map_ram, achievements_disabled, cancel_xrgb, cancel_map;
    uintptr_t mapped_address;
    uint8_t *mapped_scratch;
    /* AV announcements the next frame must make before its video. */
    unsigned expect_av_infos, expect_geometries;
    /* Scripted RetroPad buttons, one bit per joypad ID, and the queries
       made for each port. */
    bool pad_script;
    uint16_t pad_buttons[2];
    unsigned pad_queries[2];
    /* Scripted analog axes per port (right X, right Y, left X, left Y) and
       the analog queries made for each port. */
    int16_t pad_sticks[2][4];
    unsigned stick_queries[2];
    bool controller_info, input_descriptors;
    /* obelisk_ps1_analog, or NULL for the default. */
    const char *analog, *filter;
    bool offer_rumble;
    unsigned rumble_requests;
    /* Every rumble call: field, port, effect and strength. */
    unsigned field, rumbles;
    struct rumble_call { unsigned field, port, effect, strength; } rumble[32];
} frontend;

static struct frame {
    bool active;
    unsigned videos, polls, av_infos, geometries;
    size_t audio_frames, expected_audio_frames;
    struct retro_system_av_info av;
    struct retro_game_geometry geometry;
} frame;

static void set_memory_map(const struct retro_memory_map *map)
{
    CHECK(map != NULL);
    uint8_t *ram = core.retro_get_memory_data(RETRO_MEMORY_SYSTEM_RAM);
    size_t size = core.retro_get_memory_size(RETRO_MEMORY_SYSTEM_RAM);
    if (map->num_descriptors == 0) {
        CHECK(ram == NULL && size == 0);
        frontend.mapped_scratch = NULL;
    } else {
        CHECK(frontend.may_map_ram && map->num_descriptors == 2 && map->descriptors != NULL);
        const struct retro_memory_descriptor *d = map->descriptors;
        CHECK(d->flags == RETRO_MEMDESC_SYSTEM_RAM);
        CHECK(ram != NULL && (uintptr_t)ram % 4096 == 0 && d->ptr == ram);
        CHECK(d->offset == 0 && d->start == 0 && d->select == 0 && d->disconnect == 0);
        CHECK((size == PS1_RAM_SIZE || size == 32u << 20) && d->len == size);
        const struct retro_memory_descriptor *scratch = &map->descriptors[1];
        CHECK(scratch->ptr && scratch->ptr != ram && scratch->flags == RETRO_MEMDESC_SYSTEM_RAM);
        if (size == PS1_RAM_SIZE) {
            CHECK(scratch->start == 0x1f800000 && scratch->len == 1024);
        } else {
            CHECK(scratch->start == 0x70000000 && scratch->len == 16384);
        }
        CHECK(!scratch->offset && !scratch->select && !scratch->disconnect && !scratch->addrspace);
        frontend.mapped_scratch = scratch->ptr;
    }
    frontend.mapped_address = (uintptr_t)ram;
    if (ram && frontend.cancel_map) {
        frontend.cancel_map = false;
        frontend.may_map_ram = false;
        core.retro_unload_game();
        CHECK(frontend.mapped_address == 0);
    }
}

static bool RETRO_CALLCONV set_rumble(unsigned port, enum retro_rumble_effect effect, uint16_t strength)
{
    CHECK(frontend.offer_rumble && port < 2 && (effect == RETRO_RUMBLE_STRONG || effect == RETRO_RUMBLE_WEAK));
    CHECK(frontend.rumbles < sizeof(frontend.rumble) / sizeof(frontend.rumble[0]));
    frontend.rumble[frontend.rumbles++] = (struct rumble_call){ frontend.field, port, effect, strength };
    return true;
}

static bool RETRO_CALLCONV environment(unsigned command, void *data)
{
    CHECK(!frontend.idle_run);
    switch (command) {
#ifdef OBELISK_METAL_PROBE
    case 0x4f420004u:
        if (!getenv("OBELISK_PROBE_METAL_V2")) return false;
        /* fall through */
    case 0x4f420001u:
        // The same refusal/re-entry scenarios apply to hardware negotiation.
        frontend.requested_xrgb = true;
        if (frontend.cancel_xrgb) core.retro_unload_game();
        return frontend.allow_xrgb && probe_get_metal(data);
#endif
#ifdef OBELISK_VULKAN_PROBE
    case 0x4f420003u: /* RetroPal controlled Vulkan destroy, opt in per test. */
        if (!getenv("OBELISK_PROBE_CONTROLLED_DESTROY")) return false;
        *(uint32_t*)data = 1;
        return true;
    case RETRO_ENVIRONMENT_SET_HW_RENDER:
        frontend.requested_xrgb = true;
        if (frontend.cancel_xrgb) { core.retro_unload_game(); return false; }
        return frontend.allow_xrgb && probe_vk_context(data);
    case RETRO_ENVIRONMENT_GET_HW_RENDER_INTERFACE:
        return probe_vk_interface(data);
#endif
    case RETRO_ENVIRONMENT_SET_DISK_CONTROL_INTERFACE:
        CHECK(data);
        frontend.disks = *(struct retro_disk_control_callback *)data;
        return true;
    case RETRO_ENVIRONMENT_SET_VARIABLES: {
        const struct retro_variable *v = data;
        bool bios = false;
        CHECK(frontend.setting_environment && v);
        ++frontend.option_sets;
        bool analog = false, incomplete = false, trace = false, filter = false;
        for (; v->key; ++v) {
            if (strcmp(v->key, "obelisk_ps1_bios") == 0) {
                CHECK(!bios && strstr(v->value, "; auto|sony|openbios"));
                bios = true;
            } else if (strcmp(v->key, "obelisk_no_game") == 0) {
                CHECK(strstr(v->value, "; ps1|ps2"));
            } else if (strcmp(v->key, "obelisk_ps2_bios") == 0) {
                CHECK(strstr(v->value, "; auto|strict_region|any_region"));
            } else if (strcmp(v->key, "obelisk_ps2_deinterlace") == 0) {
                CHECK(strstr(v->value, "; auto|weave|bob"));
            } else if (strcmp(v->key, "obelisk_ps1_incomplete_disc") == 0) {
                CHECK(!incomplete && strstr(v->value, "; disabled|enabled"));
                incomplete = true;
            } else if (strcmp(v->key, "obelisk_ps1_filter") == 0) {
                CHECK(!filter && strstr(v->value, "; native|pixel|smooth|sharp|enhanced"));
                filter = true;
            } else if (strcmp(v->key, "obelisk_ps1_trace") == 0) {
                CHECK(!trace && strstr(v->value, "; disabled|enabled"));
                trace = true;
            } else if (strcmp(v->key, "obelisk_ps1_analog") == 0) {
                CHECK(!analog && strstr(v->value, "; digital|analog"));
                analog = true;
            } else {
                CHECK(!frontend.vk_option && strcmp(v->key, "obelisk_vk_feedback") == 0);
                frontend.vk_option = true;
            }
        }
        CHECK(bios && analog && incomplete && trace && filter && !v->value);
        return true;
    }
    case RETRO_ENVIRONMENT_SET_CONTROLLER_INFO: {
        const struct retro_controller_info *info = data;
        CHECK(frontend.setting_environment && info && !frontend.controller_info);
        for (unsigned port = 0; port < 2; ++port) {
            const struct retro_controller_description *types = info[port].types;
            CHECK(info[port].num_types == 2 && types);
            CHECK(types[0].id == RETRO_DEVICE_JOYPAD &&
                  strcmp(types[0].desc, "PlayStation Digital Controller") == 0);
            CHECK(types[1].id == RETRO_DEVICE_SUBCLASS(RETRO_DEVICE_ANALOG, 1) &&
                  strcmp(types[1].desc, "DualShock") == 0);
        }
        CHECK(info[2].types == NULL && info[2].num_types == 0);
        frontend.controller_info = true;
        return true;
    }
    case RETRO_ENVIRONMENT_SET_INPUT_DESCRIPTORS: {
        const struct retro_input_descriptor *d = data;
        CHECK(frontend.setting_environment && d && !frontend.input_descriptors);
        unsigned named[2] = { 0 }, axes = 0;
        for (; d->description; ++d) {
            CHECK(d->port < 2 && *d->description);
            if (d->device == RETRO_DEVICE_JOYPAD) {
                CHECK(d->index == 0 && d->id <= RETRO_DEVICE_ID_JOYPAD_R3);
            } else {
                CHECK(d->device == RETRO_DEVICE_ANALOG && d->index <= RETRO_DEVICE_INDEX_ANALOG_RIGHT &&
                      d->id <= RETRO_DEVICE_ID_ANALOG_Y);
                ++axes;
            }
            ++named[d->port];
        }
        CHECK(named[0] == 20 && named[1] == 20 && axes == 8);
        frontend.input_descriptors = true;
        return true;
    }
    case RETRO_ENVIRONMENT_GET_RUMBLE_INTERFACE:
        CHECK(data != NULL);
        ++frontend.rumble_requests;
        if (!frontend.offer_rumble)
            return false;
        ((struct retro_rumble_interface *)data)->set_rumble_state = set_rumble;
        return true;
    case RETRO_ENVIRONMENT_GET_LOG_INTERFACE:
        ((struct retro_log_callback *)data)->log = trace_log;
        return true;
    case RETRO_ENVIRONMENT_GET_SYSTEM_DIRECTORY:
        ++frontend.dir_queries;
        *(const char **)data = frontend.system_dir;
        return true;
    case RETRO_ENVIRONMENT_GET_VARIABLE: {
        struct retro_variable *v = data;
        if (strcmp(v->key, "obelisk_ps1_filter") == 0) {
            v->value = frontend.filter;
#ifdef OBELISK_OPERATOR_VFS
            if (use_operator_vfs)
                v->value = getenv("OBELISK_OPERATOR_FILTER");
#endif
            return v->value != NULL;
        }
        if (strcmp(v->key, "obelisk_ps1_trace") == 0) {
            const char *trace = getenv("OBELISK_PROBE_TRACE");
            v->value = trace && strcmp(trace, "1") == 0 ? "enabled" : "disabled";
            return true;
        }
        if (strcmp(v->key, "obelisk_ps1_incomplete_disc") == 0) {
            v->value = frontend.incomplete_disc;
            return v->value != NULL;
        }
        if (strcmp(v->key, "obelisk_ps1_analog") == 0) {
            v->value = frontend.analog;
            return v->value != NULL;
        }
        if (strcmp(v->key, "obelisk_no_game") == 0) {
            v->value = frontend.no_game;
            return v->value != NULL;
        }
        if (strcmp(v->key, "obelisk_ps2_bios") == 0) {
            v->value = frontend.ps2_bios;
            return v->value != NULL;
        }
        if (strcmp(v->key, "obelisk_ps1_bios") != 0)
            return false;
        ++frontend.bios_queries;
        v->value = frontend.bios;
        return v->value != NULL;
    }
    case RETRO_ENVIRONMENT_GET_VFS_INTERFACE:
        CHECK(frontend.setting_environment && !frontend.requested_vfs);
        frontend.requested_vfs = true;
#ifdef OBELISK_OPERATOR_VFS
        if (use_operator_vfs)
            return probe_operator_vfs(data);
#endif
        return offer_vfs(data);
    case RETRO_ENVIRONMENT_SET_MESSAGE: {
        const struct retro_message *message = data;
        CHECK(message != NULL);
        const char *text = message->msg;
        if (vfs.firmware) {
            CHECK(text && message->frames && strlen(text) < sizeof(frontend.firmware_message));
            strcpy(frontend.firmware_message, text);
            ++frontend.messages;
            return true;
        }
        bool halt_case = frontend.expected_message == ps1_break_message;
        if (halt_case || (text && (strcmp(text, ps1_message) == 0 || strcmp(text, ps2_message) == 0 ||
                                   strncmp(text, "PS1 halted:", sizeof("PS1 halted:") - 1) == 0))) {
            if (!text || !frontend.expected_message || strcmp(text, frontend.expected_message) != 0) {
                fprintf(stderr, "%s: unexpected core message: %s\n", scenario, text ? text : "(null)");
                exit(EXIT_FAILURE);
            }
            CHECK(message->frames > 0 && (!halt_case || frame.active));
            ++frontend.messages;
        }
        return true;
    }
    case RETRO_ENVIRONMENT_SET_MEMORY_MAPS:
        set_memory_map(data);
        return true;
    case RETRO_ENVIRONMENT_SET_SYSTEM_AV_INFO: {
        CHECK(frame.active && frame.videos == 0 && data != NULL);
        frame.av = *(const struct retro_system_av_info *)data;
        ++frame.av_infos;
        /* The core holds no lock across the call: re-entry must not block. */
        struct retro_system_av_info current = {0};
        core.retro_get_system_av_info(&current);
        CHECK(current.timing.sample_rate == frame.av.timing.sample_rate);
        return true;
    }
    case RETRO_ENVIRONMENT_SET_GEOMETRY:
        CHECK(frame.active && frame.videos == 0 && data != NULL);
        frame.geometry = *(const struct retro_game_geometry *)data;
        ++frame.geometries;
        return true;
    case RETRO_ENVIRONMENT_SET_SUPPORT_ACHIEVEMENTS:
        CHECK(data != NULL && !*(const bool *)data);
        frontend.achievements_disabled = true;
        return true;
    case RETRO_ENVIRONMENT_SET_SUPPORT_NO_GAME:
        CHECK(frontend.setting_environment && data != NULL);
        frontend.advertised_no_game = *(const bool *)data;
        return frontend.allow_no_game;
    case RETRO_ENVIRONMENT_SET_PIXEL_FORMAT:
        CHECK(data != NULL);
        if (*(const enum retro_pixel_format *)data != RETRO_PIXEL_FORMAT_XRGB8888)
            return false;
        frontend.requested_xrgb = true;
        if (!frontend.allow_xrgb || frontend.cancel_xrgb) {
            CHECK(core.retro_get_memory_data(RETRO_MEMORY_SYSTEM_RAM) == NULL);
            CHECK(core.retro_get_memory_size(RETRO_MEMORY_SYSTEM_RAM) == 0);
        }
        if (frontend.cancel_xrgb)
            core.retro_unload_game();
        return frontend.allow_xrgb;
    default:
        return false;
    }
}

static void diagnostic_video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    CHECK(frame.active && frame.videos == 0);
    CHECK(frontend.requested_xrgb && frontend.allow_xrgb);
    CHECK(data != NULL && data != RETRO_HW_FRAME_BUFFER_VALID && (uintptr_t)data % 64 == 0);
    CHECK(width == 4 && height == 4 && pitch == 16);
    for (unsigned y = 0; y < height; ++y) {
        for (unsigned x = 0; x < width; ++x) {
            uint32_t pixel;
            memcpy(&pixel, (const uint8_t *)data + y * pitch + x * sizeof(pixel), sizeof(pixel));
            CHECK(pixel == (((x * 0x55u) << 16) | ((y * 0x55u) << 8) | 0x33u));
        }
    }
    ++frame.videos;
}

static void RETRO_CALLCONV audio_sample(int16_t left, int16_t right)
{
    CHECK(frame.active && !frontend.batch && frame.audio_frames < frame.expected_audio_frames);
    CHECK(left == 0 && right == 0);
    ++frame.audio_frames;
}

static size_t RETRO_CALLCONV audio_batch(const int16_t *data, size_t frames)
{
    CHECK(frame.active && frontend.batch && frames <= frame.expected_audio_frames - frame.audio_frames);
    CHECK(data != NULL && frames > 0);
    for (size_t i = 0; i < 2 * frames; ++i)
        CHECK(data[i] == 0);
    frame.audio_frames += frames;
    return frames;
}

static void RETRO_CALLCONV poll_input(void)
{
    CHECK(frame.active);
    ++frame.polls;
}

static int16_t RETRO_CALLCONV read_input(unsigned port, unsigned device, unsigned index, unsigned id)
{
    CHECK(frame.active && frame.polls > 0);
    frontend.input_queried = true;
    if (frontend.pad_script) {
        CHECK(port < 2);
        if (device == RETRO_DEVICE_ANALOG) {
            CHECK(index <= RETRO_DEVICE_INDEX_ANALOG_RIGHT && id <= RETRO_DEVICE_ID_ANALOG_Y);
            ++frontend.stick_queries[port];
            /* Right stick first, as the DualShock sends it. */
            return frontend.pad_sticks[port][(1 - index) * 2 + id];
        }
        CHECK(device == RETRO_DEVICE_JOYPAD && index == 0 && id <= RETRO_DEVICE_ID_JOYPAD_R3);
        ++frontend.pad_queries[port];
        return (frontend.pad_buttons[port] >> id) & 1;
    }
    return port == 0 && device == RETRO_DEVICE_JOYPAD && index == 0 && id == RETRO_DEVICE_ID_JOYPAD_A;
}

static void run_frame(size_t expected_audio_frames)
{
    frame = (struct frame){ .active = true, .expected_audio_frames = expected_audio_frames };
    core.retro_run();
    frame.active = false;
    CHECK(frame.videos == 1);
    CHECK(frame.audio_frames == frame.expected_audio_frames);
    CHECK(frame.polls > 0);
    CHECK(frame.av_infos == frontend.expect_av_infos && frame.geometries == frontend.expect_geometries);
    frontend.expect_av_infos = frontend.expect_geometries = 0;
}

static void run_idle(void)
{
    frontend.idle_run = true;
    core.retro_run();
    frontend.idle_run = false;
}

static void check_identity(void)
{
    static struct retro_system_info info;
    CHECK(core.retro_api_version() == RETRO_API_VERSION);
    core.retro_get_system_info(&info);
    CHECK(info.library_name && strcmp(info.library_name, "Obelisk PSX") == 0);
    CHECK(info.library_version && info.library_version[0] != '\0');
    CHECK(info.valid_extensions && strcmp(info.valid_extensions, "exe|elf|cue|chd|iso|cso|zso|bin|m3u") == 0);
    CHECK(info.need_fullpath);
    info = (struct retro_system_info){0};
}

static void check_av_info(void)
{
    struct retro_system_av_info av = {0};
    core.retro_get_system_av_info(&av);
    CHECK(av.geometry.base_width == 4 && av.geometry.base_height == 4);
    CHECK(av.geometry.max_width == 4 && av.geometry.max_height == 4);
    CHECK(isfinite(av.geometry.aspect_ratio));
    CHECK(av.timing.fps == 60.0 && av.timing.sample_rate == 48000.0);
}

/* A PS1 session (`ram` set) also exposes memory card 1 as 128 KiB of save
   RAM; nothing else exposes storage. */
static void check_storage(const uint8_t *ram)
{
    const unsigned ids[] = { RETRO_MEMORY_RTC, RETRO_MEMORY_SYSTEM_RAM, RETRO_MEMORY_VIDEO_RAM };
    CHECK(frontend.mapped_address == (uintptr_t)ram);
    for (size_t i = 0; i < sizeof(ids) / sizeof(ids[0]); ++i) {
        const uint8_t *expected = ids[i] == RETRO_MEMORY_SYSTEM_RAM ? ram : NULL;
        CHECK(core.retro_get_memory_data(ids[i]) == expected);
        CHECK(core.retro_get_memory_size(ids[i]) == (expected ? (size_t)PS1_RAM_SIZE : 0));
    }
    const uint8_t *card = core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM);
    CHECK(ram ? card != NULL && card != ram : card == NULL);
    CHECK(core.retro_get_memory_size(RETRO_MEMORY_SAVE_RAM) == (ram ? 128u * 1024 : 0));
    uint8_t state[16] = {0};
    CHECK(core.retro_serialize_size() == (ram ? 4u * 1024 * 1024 : 0));
    CHECK(!core.retro_serialize(state, sizeof(state)));
    CHECK(!core.retro_unserialize(state, sizeof(state)));
}

static void refuse_game(const struct retro_game_info *game, const char *expected_message)
{
    begin_io(game->path);
    frontend.expected_message = expected_message;
    frontend.messages = 0;
    CHECK(!core.retro_load_game(game));
    frontend.expected_message = NULL;
    CHECK(frontend.messages == (unsigned)(expected_message != NULL));
    end_io();
}

static size_t read_fixture(const char *name, uint8_t *bytes, size_t capacity)
{
    int fd = openat(vfs.root_fd, name, O_RDONLY);
    CHECK(fd >= 0);
    FILE *file = fdopen(fd, "rb");
    CHECK(file != NULL);
    size_t size = fread(bytes, 1, capacity, file);
    CHECK(size > 0 && fgetc(file) == EOF && !ferror(file));
    CHECK(fclose(file) == 0);
    return size;
}

static void reject_content(void)
{
    const char *path = FIXTURE("unsupported.iso");
    uint8_t bytes[64];
    size_t size = read_fixture("unsupported.iso", bytes, sizeof(bytes));
    const struct retro_game_info games[] = {
        { .path = path },
        { .data = bytes, .size = size },
        { .path = path, .data = bytes, .size = size },
    };
    for (size_t i = 0; i < sizeof(games) / sizeof(games[0]); ++i) {
        refuse_game(&games[i], NULL);
        run_idle();
    }
    begin_io(path);
    CHECK(!core.retro_load_game_special(1, &games[2], 1));
    end_io();
    run_idle();
}

static void reject_path(const char *uri, const char *expected_message)
{
    scenario = uri;
    const struct retro_game_info game = { .path = uri };
    refuse_game(&game, expected_message);
    run_idle();
    check_storage(NULL);
}

static void check_media(void)
{
    if (vfs.mode != VFS_AVAILABLE) {
        reject_path(FIXTURE("ps1.iso"), NULL);
        CHECK(io.bytes == 0);
        return;
    }

    enum image_type { FLAT, CUE, CHD };
    static const struct { const char *uri, *message; enum image_type type; } images[] = {
        { FIXTURE("ps1.iso"), ps1_message, FLAT },
        { FIXTURE("ps2.iso"), ps2_message, FLAT },
        { FIXTURE("ps1.bin"), ps1_message, FLAT },
        { FIXTURE("ps1.cue"), ps1_message, CUE },
        { FIXTURE("mixed.cue"), ps1_message, CUE },
        { FIXTURE("trailing-multi.cue"), ps1_message, CUE },
        { FIXTURE("trailing-single.cue"), ps1_message, CUE },
        { FIXTURE("trailing.chd"), ps1_message, CHD },
        { FIXTURE("ps1.chd"), ps1_message, CHD },
        { FIXTURE("ps2.chd"), ps2_message, CHD },
        { FIXTURE("phase1a-disc.exe"), ps1_message, FLAT },
        { FIXTURE("ps2.misleading"), ps1_message, FLAT },
        { FIXTURE("ps1.misleading"), ps2_message, FLAT },
    };
    for (size_t i = 0; i < sizeof(images) / sizeof(images[0]); ++i) {
        reject_path(images[i].uri, images[i].message);
        CHECK(io.opens > 0 && io.bytes > io.companion_bytes);
        if (images[i].type != CHD) {
            CHECK(io.partial_reads > 0);
            CHECK(io.bytes < io.largest_file);
        }
        if (images[i].type == CUE)
            CHECK(io.companion_bytes > 0);
    }

    static const char *const malformed[] = {
        FIXTURE("probe-truncated.iso"), FIXTURE("probe-wrong-exe.iso"), FIXTURE("probe-x86-elf.iso"),
        FIXTURE("probe-truncated.chd"), FIXTURE("probe-bad.cue"), FIXTURE("probe-missing-track.cue"),
        FIXTURE("trailing-data.bin"), FIXTURE("audio-only.cue"),
    };
    for (size_t i = 0; i < sizeof(malformed) / sizeof(malformed[0]); ++i) {
        reject_path(malformed[i], NULL);
        CHECK(io.opens > 0);
    }
    reject_path(FIXTURE("probe-absent.iso"), NULL);
    CHECK(io.attempts > 0 && io.opens == 0);
    vfs.fault = REJECT_SEEK;
    reject_path(FIXTURE("ps1.iso"), NULL);
    CHECK(io.rejected_seeks > 0);
    vfs.fault = EARLY_EOF;
    reject_path(FIXTURE("ps2.iso"), NULL);
    CHECK(io.early_eofs > 0);
    vfs.fault = REJECT_SIZE;
    reject_path(FIXTURE("ps1.iso"), NULL);
    CHECK(io.opens == 1 && io.closes == 1 && io.bytes == 0);
    vfs.fault = CANCEL_ON_READ;
    reject_path(FIXTURE("ps2.iso"), NULL);
    CHECK(io.bytes > 0 && io.opens == io.closes);
    vfs.fault = NORMAL_IO;
    reject_path(FIXTURE("probe-large.iso"), ps2_message);
    CHECK(io.highest_seek > UINT32_MAX && io.largest_file > UINT32_MAX && io.bytes < 65536);
    static bool reported_sparse;
    if (!reported_sparse) {
        printf("sparse PS2 ISO: read %llu of %llu bytes through VFS\n",
               (unsigned long long)io.bytes, (unsigned long long)io.largest_file);
        reported_sparse = true;
    }
    reject_path(FIXTURE("ps1.iso"), ps1_message);
}

#include "ps1_probe.h"

static void RETRO_CALLCONV video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    if (guest.exe)
        ps1_video(data, width, height, pitch);
    else
        diagnostic_video(data, width, height, pitch);
}

#include "ps2_probe.h"

enum session_mode { BATCH_AUDIO, SAMPLE_AUDIO, REFUSE_XRGB, REFUSE_NO_GAME };

static void session(const char *label, bool diagnostic, enum session_mode mode, enum vfs_mode service)
{
    scenario = label;
    vfs.mode = service;
    frontend = (struct frontend){
        .allow_no_game = mode != REFUSE_NO_GAME,
        .allow_xrgb = mode != REFUSE_XRGB,
        .batch = mode != SAMPLE_AUDIO,
        .setting_environment = true,
    };
    core.retro_set_environment(environment);
    frontend.setting_environment = false;
    CHECK(frontend.advertised_no_game);
    CHECK(frontend.option_sets == 1 && frontend.vk_option == diagnostic);
    CHECK(frontend.controller_info && frontend.input_descriptors);
    CHECK(frontend.requested_vfs);
    set_video_callback(video);
    core.retro_set_audio_sample(audio_sample);
    core.retro_set_audio_sample_batch(frontend.batch ? audio_batch : NULL);
    core.retro_set_input_poll(poll_input);
    core.retro_set_input_state(read_input);
    check_identity();
    core.retro_init();
    check_storage(NULL);
    run_idle();
    check_ps1();
    scenario = label;
    reject_content();
    check_media();
    check_ps2();
    CHECK((frontend.dir_queries != 0) == (vfs.mode == VFS_AVAILABLE) && !frontend.bios_queries);
    scenario = label;
    frontend.requested_xrgb = false;
    frontend.input_queried = false;
    check_storage(NULL);

    if (diagnostic && frontend.allow_no_game && frontend.allow_xrgb) {
        const struct retro_game_info actual = { .path = FIXTURE("unsupported.iso") };
        for (unsigned load = 0; load < 2; ++load) {
            CHECK(core.retro_load_game(NULL));
            CHECK(frontend.requested_xrgb);
            check_av_info();
            core.retro_set_controller_port_device(0, RETRO_DEVICE_JOYPAD);
            unsigned region = core.retro_get_region();
            CHECK(region == RETRO_REGION_NTSC || region == RETRO_REGION_PAL);
            check_storage(NULL);
            core.retro_cheat_set(0, true, "00000000 0000");
            core.retro_cheat_reset();
            run_frame(800);
            CHECK(!core.retro_load_game(NULL));
            refuse_game(&actual, NULL);
            run_frame(800);
            core.retro_reset();
            run_frame(800);
            core.retro_unload_game();
            run_idle();
        }
        CHECK(frontend.input_queried);
    } else {
        CHECK(!core.retro_load_game(NULL));
        if (mode == REFUSE_XRGB)
            CHECK(frontend.requested_xrgb);
        run_idle();
    }
    check_storage(NULL);
    core.retro_deinit();
    CHECK(io.opens == io.closes);
}

#include "firmware_probe.h"

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "--layout") == 0) {
        print_layout();
        return EXIT_SUCCESS;
    }
    bool operator_mode = false;
#ifdef OBELISK_OPERATOR_VFS
    operator_mode = argc == 4 && (strcmp(argv[1], "operator-rom") == 0 || strcmp(argv[1], "operator-bios") == 0);
#endif
    if (argc != 4 || (!operator_mode && strcmp(argv[1], "default") != 0 && strcmp(argv[1], "diagnostic") != 0 &&
                      strcmp(argv[1], "firmware-probe") != 0 && strcmp(argv[1], "bios") != 0)) {
        fprintf(stderr, "usage: %s --layout | {default|diagnostic|firmware-probe|bios} CORE-LIBRARY FIXTURE-DIRECTORY\n", argv[0]);
        return EXIT_FAILURE;
    }
    bool diagnostic = strcmp(argv[1], "diagnostic") == 0;
    void *handle = dlopen(argv[2], RTLD_NOW | RTLD_LOCAL);
    if (!handle) {
        fprintf(stderr, "dlopen(%s): %s\n", argv[2], dlerror());
        return EXIT_FAILURE;
    }
#define RESOLVE(name) core.name = (__typeof__(&name))load_symbol(handle, #name);
    ENTRY_POINTS(RESOLVE)
#undef RESOLVE
#ifdef OBELISK_OPERATOR_VFS
    if (operator_mode) {
        use_operator_vfs = true;
        bool bios = strcmp(argv[1], "operator-bios") == 0;
        enum operator_result result = check_operator_content(bios ? argv[3] : getenv("OBELISK_OPERATOR_SYSTEM"), bios ? NULL : argv[3]);
        CHECK(dlclose(handle) == 0);
        if (result == OPERATOR_IDENTIFIED && (getenv("OBELISK_OPERATOR_START_STATE") || getenv("OBELISK_OPERATOR_END_STATE"))) {
            fprintf(stderr, "A checkpoint requires a running PS1 session.\n");
            return EXIT_FAILURE;
        }
        return result == OPERATOR_RUNNING || result == OPERATOR_IDENTIFIED ? EXIT_SUCCESS : EXIT_FAILURE;
    }
#endif
    vfs.root_fd = open(argv[3], O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    CHECK(vfs.root_fd >= 0);
    if (strcmp(argv[1], "bios") == 0) {
        CHECK(check_operator_content(FIXTURE(""), NULL) != OPERATOR_REFUSED);
    } else if (!diagnostic) {
        check_firmware(strcmp(argv[1], "firmware-probe") == 0);
    }
    if (diagnostic || strcmp(argv[1], "default") == 0) {
        session("first init, batch audio", diagnostic, BATCH_AUDIO, VFS_AVAILABLE);
        session("reopen, VFS refused", diagnostic, BATCH_AUDIO, VFS_REFUSED);
        session("reopen, incomplete VFS", diagnostic, BATCH_AUDIO, VFS_MISSING_READ);
        if (diagnostic)
            session("reopen, pixel format refused", true, REFUSE_XRGB, VFS_AVAILABLE);
        session("reopen, sample audio", diagnostic, SAMPLE_AUDIO, VFS_AVAILABLE);
        if (diagnostic)
            session("reopen, no-game refused", true, REFUSE_NO_GAME, VFS_AVAILABLE);
    }
#ifdef OBELISK_VULKAN_PROBE
    CHECK(probe_vk_frames() > 0);
    printf("Vulkan PS1 frames checked: %u\n",probe_vk_frames());
#endif
#ifdef OBELISK_METAL_PROBE
    CHECK(probe_metal_frames() > 0);
    printf("Native Metal frames checked: %u\n", probe_metal_frames());
#endif
    CHECK(dlclose(handle) == 0);
    CHECK(close(vfs.root_fd) == 0);
    printf("%s: core conformance passed\n", argv[1]);
    return EXIT_SUCCESS;
}
