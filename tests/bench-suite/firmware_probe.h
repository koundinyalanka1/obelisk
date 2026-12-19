/* No-content boot through the actual Libretro library. */
static void RETRO_CALLCONV firmware_video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    CHECK(frame.active && frame.polls == 1 && data && width == 256 && height == 240);
    CHECK(pitch == width * sizeof(uint32_t));
    ++frame.videos;
}

static void firmware_environment(bool allow_no_game, enum vfs_mode service)
{
    vfs.firmware = true;
    vfs.mode = service;
    frontend = (struct frontend){
        .allow_no_game = allow_no_game, .allow_xrgb = true, .may_map_ram = true,
        .setting_environment = true, .batch = true,
    };
    core.retro_set_environment(environment);
    frontend.setting_environment = false;
    CHECK(frontend.advertised_no_game && frontend.option_sets == 1 && !frontend.vk_option);
    CHECK(frontend.controller_info && frontend.input_descriptors);
    set_video_callback(firmware_video);
    core.retro_set_input_poll(poll_input);
    core.retro_set_input_state(read_input);
    core.retro_set_audio_sample_batch(audio_batch);
    core.retro_init();
}

static bool load_firmware(const char *dir, const char *option)
{
    frontend.messages = 0;
    frontend.firmware_message[0] = 0;
    frontend.system_dir = dir;
    frontend.bios = option;
    begin_io(dir ? dir : "");
    bool loaded = core.retro_load_game(NULL);
    end_io();
    if (!loaded)
        check_storage(NULL);
    return loaded;
}

static void boot_fixture(const char *dir, const char *option, uint32_t signature, bool pal)
{
    CHECK(load_firmware(dir, option));
    CHECK(frontend.messages == 0 && io.bytes >= 524288 && io.partial_reads);
    CHECK(core.retro_get_region() == (pal ? RETRO_REGION_PAL : RETRO_REGION_NTSC));
    struct retro_system_av_info av;
    core.retro_get_system_av_info(&av);
    double rate = pal ? 107386350.0 / (6810 * 314) : 1431818.0 / 23933;
    CHECK(fabs(av.timing.fps - rate) < 1e-9 && av.timing.sample_rate == 44100.0);
    uint8_t *ram = ps1_ram();
    check_storage(ram);
    unsigned queries = frontend.bios_queries;
    for (unsigned i = 0; i < 2; ++i) {
        CHECK(ram_word(ram, 0x100) == 0);
        run_frame((size_t)(44100 / rate));
        CHECK(ram_word(ram, 0x100) == signature && frontend.messages == 0);
        frontend.bios = "invalid-after-load";
        core.retro_reset();
        CHECK(ps1_ram() == ram && frontend.bios_queries == queries);
    }
    core.retro_unload_game();
    check_storage(NULL);
    CHECK(core.retro_get_region() == RETRO_REGION_NTSC);
}

/* This ROM starts at the reset vector and uses Setloc, ReadN, the response
 * IRQs and DMA3 to copy the entire primary volume descriptor to guest RAM. */
static void check_disc_reader(void)
{
    uint8_t expected[2048];
    int fd = openat(vfs.root_fd, "ps1.iso", O_RDONLY);
    CHECK(fd >= 0 && pread(fd, expected, sizeof(expected), 16 * 2048) == sizeof(expected));
    CHECK(close(fd) == 0);
    uint8_t *checkpoint = NULL;
    const char *paths[] = { FIXTURE("ps1.iso"), FIXTURE("ps1.cue"), FIXTURE("ps1.chd") };
    for (size_t i = 0; i < sizeof(paths) / sizeof(paths[0]); ++i) {
        scenario = paths[i];
        begin_io(paths[i]);
        frontend.system_dir = FIXTURE("disc-reader");
        frontend.bios = "auto";
        frontend.messages = 0;
        struct retro_game_info game = { .path = paths[i] };
        CHECK(core.retro_load_game(&game) && io.opens == io.closes + 1);
        unsigned opens = io.opens;
        uint8_t *ram = ps1_ram();
        for (unsigned replay = 0; replay < 2; ++replay) {
            CHECK(ram_word(ram, 0x100) == 0);
            for (unsigned field = 0; field < 4 && !ram_word(ram, 0x100); ++field) {
                frame = (struct frame){ .active = true, .expected_audio_frames = 1024 };
                core.retro_run();
                frame.active = false;
                CHECK(frame.videos == 1 && frame.audio_frames > 0 && !frontend.messages);
                if (field == 0) {
                    if (!checkpoint) checkpoint = save_ps1_state();
                    else restore_ps1_state(checkpoint);
                }
            }
            CHECK(ram_word(ram, 0x100) == 0xcd03);
            CHECK(!memcmp(ram + 0x1000, expected, sizeof(expected)));
            core.retro_reset();
            CHECK(io.opens == opens && ps1_ram() == ram);
        }
        if (i == 0) {
            struct retro_disk_control_callback disk = frontend.disks;
            CHECK(disk.get_num_images() == 1 && disk.get_image_index() == 0 && !disk.get_eject_state());
            CHECK(!disk.set_image_index(0) && !disk.replace_image_index(0, NULL));
            CHECK(disk.set_eject_state(true) && disk.set_eject_state(true) && disk.get_eject_state());
            CHECK(io.opens == io.closes);
            CHECK(!core.retro_unserialize(checkpoint, core.retro_serialize_size()));
            CHECK(disk.get_eject_state());
            CHECK(disk.add_image_index() && disk.get_num_images() == 2 && !disk.set_image_index(1));
            struct retro_game_info replacement = { .path = FIXTURE("ps2.iso") };
            CHECK(!disk.replace_image_index(1, &replacement));
            replacement.path = FIXTURE("ps1.cue");
            CHECK(disk.replace_image_index(1, &replacement) && disk.set_image_index(1));
            CHECK(disk.replace_image_index(0, NULL) && disk.get_image_index() == 0);
            CHECK(disk.set_image_index(5) && disk.get_image_index() >= disk.get_num_images());
            CHECK(disk.set_eject_state(false) && io.opens == io.closes);
            CHECK(disk.set_eject_state(true) && disk.set_image_index(0) && disk.set_eject_state(false));
            CHECK(io.opens == io.closes + 1 && disk.get_image_index() == 0);
            core.retro_reset();
            for (int unload = 0; unload < 2; ++unload) {
                // Reset preserves the mounted reader and its read-ahead.
                // Reopen for a guaranteed host callback on the second trial.
                if (unload) {
                    CHECK(disk.set_eject_state(true) && disk.set_eject_state(false));
                    core.retro_reset();
                }
                vfs.fault = unload ? UNLOAD_DURING_STREAM : RESET_DURING_STREAM;
                for (unsigned n = 0; n < 4 && vfs.fault != NORMAL_IO; ++n) {
                    frame = (struct frame){ .active = true, .expected_audio_frames = 1024 };
                    core.retro_run();
                    frame.active = false;
                }
                CHECK(vfs.fault == NORMAL_IO && !frame.videos && !frame.audio_frames);
                if (!unload)
                    CHECK(ps1_ram() == ram && !ram_word(ram, 0x100) && !ram_word(ram, 0x1000));
            }
            check_storage(NULL);
        } else {
            core.retro_unload_game();
        }
        end_io();
    }
    begin_io(FIXTURE("discs.m3u"));
    struct retro_game_info playlist = { .path = FIXTURE("discs.m3u") };
    frontend.system_dir = FIXTURE("disc-reader");
    CHECK(core.retro_load_game(&playlist));
    CHECK(frontend.disks.get_num_images() == 2);
    CHECK(!core.retro_unserialize(checkpoint, core.retro_serialize_size()));
    CHECK(frontend.disks.set_eject_state(true) && frontend.disks.set_image_index(1));
    CHECK(frontend.disks.set_eject_state(false) && frontend.disks.get_image_index() == 1);
    core.retro_unload_game();
    CHECK(io.opens == io.closes);
    free(checkpoint);
}

/* This generated data track has a complete boot program but no final audio
 * tracks. Only the explicit session option may accept it, including tray I/O. */
static void check_incomplete_disc(void)
{
    struct retro_game_info game = { .path = FIXTURE("trailing-reference.iso") };
    scenario = "incomplete PS1 disc option";
    begin_io(game.path);
    frontend.system_dir = FIXTURE("disc-reader");
    frontend.bios = "auto";
    frontend.incomplete_disc = NULL;
    CHECK(!core.retro_load_game(&game) && io.opens == io.closes);
    frontend.incomplete_disc = "unexpected";
    CHECK(!core.retro_load_game(&game) && io.opens == io.closes);
    CHECK(strstr(frontend.firmware_message, "obelisk_ps1_incomplete_disc"));
    frontend.incomplete_disc = "enabled";
    CHECK(core.retro_load_game(&game) && io.opens == io.closes + 1);
    struct retro_disk_control_callback disk = frontend.disks;
    CHECK(disk.set_eject_state(true) && io.opens == io.closes);
    frontend.incomplete_disc = "disabled"; /* Takes effect on the next load. */
    CHECK(disk.replace_image_index(0, &game) && disk.set_eject_state(false));
    CHECK(io.opens == io.closes + 1);
    core.retro_unload_game();
    CHECK(!core.retro_load_game(&game) && io.opens == io.closes);
    frontend.incomplete_disc = NULL;
    end_io();
}

static void check_firmware(bool synthetic)
{
    scenario = "firmware no-content negotiation";
    firmware_environment(false, VFS_AVAILABLE);
    CHECK(!load_firmware(FIXTURE("system"), NULL));
    CHECK(!io.attempts && !frontend.dir_queries && !frontend.bios_queries);
    firmware_environment(true, VFS_REFUSED);
    CHECK(!load_firmware(FIXTURE("system"), NULL));
    CHECK(!io.attempts && strstr(frontend.firmware_message, "VFS"));
    firmware_environment(true, VFS_AVAILABLE);
    CHECK(!load_firmware(NULL, "auto") && !io.attempts);
    CHECK(strstr(frontend.firmware_message, "system directory"));
    CHECK(!load_firmware("", "sony") && !io.attempts);
    CHECK(!load_firmware(FIXTURE("system"), "unlisted") && !io.attempts);
    CHECK(strstr(frontend.firmware_message, "obelisk_ps1_bios"));
    scenario = "firmware refusal reasons and handle closure";
    CHECK(!load_firmware(FIXTURE("fallback"), "sony"));
    CHECK(io.attempts == 4 && io.opens == 3 && io.bytes == 2 * 524288);
    CHECK(strstr(frontend.firmware_message, "scph5501.bin: unknown SHA-1"));
    CHECK(strstr(frontend.firmware_message, "scph5500.bin: missing or inaccessible"));
    CHECK(strstr(frontend.firmware_message, "scph5502.bin: wrong size"));
    CHECK(strstr(frontend.firmware_message, synthetic ? "openbios.bin: wrong firmware type" :
                                                     "openbios.bin: unknown SHA-1"));
    vfs.fault = EARLY_EOF;
    CHECK(!load_firmware(FIXTURE("system/"), "openbios") && io.early_eofs);
    CHECK(strstr(frontend.firmware_message, "openbios.bin: read failed"));
    vfs.fault = CANCEL_ON_READ;
    CHECK(!load_firmware(FIXTURE("system"), NULL));
    CHECK(io.attempts == 1 && !frontend.messages);
    vfs.fault = NORMAL_IO;
    if (synthetic) {
        scenario = "firmware selection, guest signature and reset";
        boot_fixture(FIXTURE("system"), NULL, 0x5502, true);
        boot_fixture(FIXTURE("system/"), "sony", 0x5502, true);
        boot_fixture(FIXTURE("system"), "openbios", 0xb105, false);
        boot_fixture(FIXTURE("fallback"), "auto", 0xb105, false);
        check_disc_reader();
        check_incomplete_disc();
        frontend.allow_xrgb = false;
        CHECK(!load_firmware(FIXTURE("system"), "auto"));
        frontend.allow_xrgb = true;
        frontend.cancel_map = true;
        CHECK(!load_firmware(FIXTURE("system"), "auto") && !frontend.cancel_map);
    } else {
        CHECK(!load_firmware(FIXTURE("system"), "auto"));
        CHECK(strstr(frontend.firmware_message, "scph5501.bin: unknown SHA-1"));
        CHECK(strstr(frontend.firmware_message, "openbios.bin: unknown SHA-1"));
    }
    core.retro_deinit();
    vfs.firmware = false;
}

/* The last operator frame, written out when OBELISK_OPERATOR_FRAME names a
   PPM file. */
static struct {
    uint32_t pixels[PS1_FILTER_WIDTH * PS1_MAX_HEIGHT];
    unsigned width, height;
    bool compare, changed;
} operator_frame;

static struct {
    uint64_t hash;
    size_t nonzero;
    unsigned peak;
    FILE *capture;
    uint8_t field[1024 * 4];
} operator_pcm;

static void RETRO_CALLCONV operator_sample(int16_t l, int16_t r)
{
    CHECK(frame.active && frame.audio_frames < frame.expected_audio_frames);
    uint32_t pair = (uint16_t)l | ((uint32_t)(uint16_t)r << 16);
    if (operator_pcm.capture) {
        uint8_t *out = operator_pcm.field + frame.audio_frames * 4;
        for (unsigned i = 0; i < 4; ++i)
            out[i] = (uint8_t)(pair >> (8 * i));
    }
    operator_pcm.hash = (operator_pcm.hash ^ pair) * UINT64_C(1099511628211);
    operator_pcm.nonzero += pair != 0;
    unsigned peak = (unsigned)(abs(l) > abs(r) ? abs(l) : abs(r));
    if (peak > operator_pcm.peak)
        operator_pcm.peak = peak;
    ++frame.audio_frames;
}

static size_t RETRO_CALLCONV operator_batch(const int16_t *pcm, size_t frames)
{
    CHECK(pcm && frames && frames <= frame.expected_audio_frames - frame.audio_frames);
    for (size_t i = 0; i < frames; ++i)
        operator_sample(pcm[2 * i], pcm[2 * i + 1]);
    return frames;
}

static void RETRO_CALLCONV operator_video(const void *data, unsigned width, unsigned height, size_t pitch)
{
    struct retro_system_av_info av;
    core.retro_get_system_av_info(&av);
    CHECK(frame.active && !frame.videos && frame.polls && data);
    CHECK(width == av.geometry.base_width && height == av.geometry.base_height);
    CHECK(width > 0 && width <= av.geometry.max_width && height > 0 && height <= av.geometry.max_height);
    CHECK(width <= PS1_FILTER_WIDTH && height <= PS1_MAX_HEIGHT);
    CHECK(pitch == width * sizeof(uint32_t));
    if (operator_frame.compare) {
        operator_frame.changed = width != operator_frame.width || height != operator_frame.height ||
            memcmp(operator_frame.pixels, data, pitch * height) != 0;
    }
    memcpy(operator_frame.pixels, data, (size_t)width * height * sizeof(uint32_t));
    operator_frame.width = width;
    operator_frame.height = height;
    ++frame.videos;
}

static void write_operator_frame(void)
{
    const char *path = getenv("OBELISK_OPERATOR_FRAME");
    if (!path)
        return;
    FILE *out = fopen(path, "wb");
    CHECK(out);
    fprintf(out, "P6\n%u %u\n255\n", operator_frame.width, operator_frame.height);
    size_t lit = 0;
    for (size_t i = 0; i < (size_t)operator_frame.width * operator_frame.height; ++i) {
        uint32_t p = operator_frame.pixels[i];
        const uint8_t rgb[3] = { (uint8_t)(p >> 16), (uint8_t)(p >> 8), (uint8_t)p };
        lit += (p & 0xffffffu) != 0;
        CHECK(fwrite(rgb, 1, 3, out) == 3);
    }
    CHECK(fclose(out) == 0);
    printf("Final capture: %zu nonblack pixels of %zu\n", lit,
           (size_t)operator_frame.width * operator_frame.height);
}

/* The first RetroPad's buttons at `field` under OBELISK_OPERATOR_SCRIPT:
   "FIELD:MASK,..." in field order, MASK holding one bit per joypad ID in
   hex. The default presses B (Cross) for fields 800-805. */
static uint16_t operator_buttons(unsigned field)
{
    const char *script = getenv("OBELISK_OPERATOR_SCRIPT");
    if (!script)
        script = "800:1,806:0";
    uint16_t buttons = 0;
    while (*script) {
        char *end;
        unsigned long at = strtoul(script, &end, 10);
        CHECK(*end == ':');
        unsigned long mask = strtoul(end + 1, &end, 16);
        CHECK(mask <= 0xffff && (*end == ',' || *end == '\0'));
        if (at > field)
            break;
        buttons = (uint16_t)mask;
        script = *end ? end + 1 : end;
    }
    return buttons;
}

static void operator_file(const char *variable, void *bytes, size_t size, bool write)
{
    const char *path = getenv(variable);
    if (!path)
        return;
    FILE *file = fopen(path, write ? "wb" : "rb");
    CHECK(file);
    CHECK((write ? fwrite(bytes, 1, size, file) : fread(bytes, 1, size, file)) == size);
    CHECK(write || (fgetc(file) == EOF && !ferror(file)));
    CHECK(fclose(file) == 0);
}

/* Host-only histogram with 0.25 ms buckets. In the overflow bucket the
   actual maximum bounds the percentile, independently of the run length. */
struct operator_field_times {
    unsigned bins[1024];
    uint64_t maximum_ns;
};

static uint64_t operator_now_ns(void)
{
    struct timespec now;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &now) == 0);
    return (uint64_t)now.tv_sec * UINT64_C(1000000000) + (uint64_t)now.tv_nsec;
}

static double operator_percentile_bound(const struct operator_field_times *times,
                                        unsigned count, unsigned percentile)
{
    uint64_t rank = ((uint64_t)count * percentile + 99) / 100;
    for (unsigned i = 0; i < 1023; ++i) {
        if (rank <= times->bins[i])
            return (i + 1) * 0.25;
        rank -= times->bins[i];
    }
    return times->maximum_ns * 1e-6;
}

/* Optional operator run: argv[3] is a system directory with BIOS slots.
 * OBELISK_OPERATOR_FIELDS (default 1200) fields run with the scripted input
 * above. Memory card 1 starts as the core formats it, or as the 128 KiB
 * image OBELISK_OPERATOR_CARD names, loaded the way a frontend loads save
 * RAM; OBELISK_OPERATOR_CARD_OUT receives it after the first run. The run
 * is then repeated in a new session with the same starting card, as a
 * frontend reloading the same save file would, and the final RAM, halt and
 * card must match. OBELISK_OPERATOR_DEVICE plugs a Libretro device id into
 * port 1 (default the joypad; 517 is the DualShock), and
 * OBELISK_OPERATOR_ANALOG sets obelisk_ps1_analog. */
enum operator_result { OPERATOR_REFUSED, OPERATOR_IDENTIFIED, OPERATOR_RUNNING, OPERATOR_HALTED };

static enum operator_result check_operator_content(const char *system_dir, const char *rom)
{
    static uint8_t start_card[128 * 1024], first_card[sizeof(start_card)];
    scenario = rom ? "operator-supplied ROM" : "operator-supplied firmware";
    firmware_environment(true, VFS_AVAILABLE);
    set_video_callback(operator_video);
    const char *limit = getenv("OBELISK_OPERATOR_FIELDS");
    unsigned max_fields = limit ? (unsigned)strtoul(limit, NULL, 10) : 1200;
    CHECK(max_fields > 0);
    uint8_t *snapshot = malloc(PS1_RAM_SIZE);
    CHECK(snapshot);
    char first_message[sizeof(frontend.firmware_message)];
    size_t first_audio = 0;
    uint64_t first_pcm = 0;
    unsigned first_fields = 0;
    uint8_t *checkpoint = NULL;
    uint8_t *final_state = NULL;
    size_t final_size = 0;
    frontend.pad_script = true;
    frontend.pad_buttons[1] = 0;
    const char *device = getenv("OBELISK_OPERATOR_DEVICE");
    frontend.analog = getenv("OBELISK_OPERATOR_ANALOG");
    enum operator_result outcome = OPERATOR_RUNNING;
    for (unsigned replay = 0; replay < 2; ++replay) {
        core.retro_set_audio_sample(operator_sample);
        core.retro_set_audio_sample_batch(replay ? NULL : operator_batch);
        operator_pcm.hash = UINT64_C(14695981039346656037);
        operator_pcm.nonzero = 0;
        operator_pcm.peak = 0;
        core.retro_set_controller_port_device(0, device ? (unsigned)strtoul(device, NULL, 10) : RETRO_DEVICE_JOYPAD);
        frontend.messages = 0;
        frontend.firmware_message[0] = '\0';
        struct retro_game_info game = { .path = rom };
        unsigned bios_queries = frontend.bios_queries;
        frontend.system_dir = system_dir;
        frontend.incomplete_disc = getenv("OBELISK_OPERATOR_INCOMPLETE_DISC");
        bool loaded = rom ? core.retro_load_game(&game) : load_firmware(system_dir, "auto");
        if (!loaded) {
            const char *message = frontend.firmware_message;
            printf("%s (0 fields executed)\n", *message ? message : "Core refused content");
            bool disc = !strcmp(message, ps1_message) || !strcmp(message, ps2_message);
            outcome = rom && !replay && disc ? OPERATOR_IDENTIFIED : OPERATOR_REFUSED;
            check_storage(NULL);
            break;
        }
        uint8_t *card = core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM);
        CHECK(card && core.retro_get_memory_size(RETRO_MEMORY_SAVE_RAM) == sizeof(start_card));
        if (!replay) {
            memcpy(start_card, card, sizeof(start_card));
            operator_file("OBELISK_OPERATOR_CARD", start_card, sizeof(start_card), false);
        }
        memcpy(card, start_card, sizeof(start_card));
        size_t audio = 0;
        unsigned fields = 0;
        const char *measure = getenv("OBELISK_OPERATOR_MEASURE_FROM");
        unsigned first = measure ? (unsigned)strtoul(measure, NULL, 10) : max_fields;
        if (getenv("OBELISK_OPERATOR_START_STATE")) {
            CHECK(measure && first < max_fields);
            size_t size = core.retro_serialize_size();
            CHECK(size > PS1_RAM_SIZE && size <= 4u * 1024 * 1024);
            uint8_t *saved = malloc(size);
            CHECK(saved);
            operator_file("OBELISK_OPERATOR_START_STATE", saved, size, false);
            CHECK(core.retro_unserialize(saved, size));
            free(saved);
            fields = first;
            if (!replay)
                memcpy(start_card, card, sizeof(start_card));
        }
        const char *pcm_path = replay ? NULL : getenv("OBELISK_OPERATOR_PCM");
        const char *pcm_from = getenv("OBELISK_OPERATOR_PCM_FROM");
        unsigned capture_from = pcm_from ? (unsigned)strtoul(pcm_from, NULL, 10) : 0;
        size_t start_audio = 0;
        uint64_t start = 0;
        struct operator_field_times times = {0};
        const bool report_fps = getenv("OBELISK_OPERATOR_FPS") != NULL;
        unsigned transitions = 0;
        size_t first_field_samples = 0;
        uint64_t call_ns = 0;
        while (fields < max_fields && !frontend.messages) {
            if (fields == first) {
                start = operator_now_ns();
                start_audio = audio;
            }
            /* Boot independently up to the same point. On the second boot
               reset the hardware before restoring the first boot's snapshot. */
            if (fields == max_fields / 2) {
                if (!replay) checkpoint = save_ps1_state();
                else restore_ps1_state(checkpoint);
            }
            frontend.pad_buttons[0] = operator_buttons(fields);
            if (pcm_path && fields == capture_from) {
                operator_pcm.capture = fopen(pcm_path, "wb");
                CHECK(operator_pcm.capture);
            }
            frame = (struct frame){ .active = true, .expected_audio_frames = 1024 };
            /* Compare successive deliveries only during synchronous readback.
               The first measured field has no measured predecessor. */
            operator_frame.compare = report_fps && fields > first;
            uint64_t field_start = fields >= first ? operator_now_ns() : 0;
            core.retro_run();
            if (fields >= first) {
                uint64_t ns = operator_now_ns() - field_start;
                call_ns += ns;
                if (fields == first) first_field_samples = frame.audio_frames;
                if (operator_frame.compare && operator_frame.changed) ++transitions;
                uint64_t bin = ns / 250000;
                ++times.bins[bin < 1023 ? bin : 1023];
                if (times.maximum_ns < ns) times.maximum_ns = ns;
            }
            frame.active = false;
            CHECK(frame.videos == 1 && frame.audio_frames > 0 && frame.polls == 1);
            if (operator_pcm.capture)
                CHECK(fwrite(operator_pcm.field, 4, frame.audio_frames, operator_pcm.capture) == frame.audio_frames);
            audio += frame.audio_frames;
            ++fields;
        }
        if (operator_pcm.capture) {
            CHECK(fclose(operator_pcm.capture) == 0);
            operator_pcm.capture = NULL;
        }
        if (fields > first) {
            double elapsed = (operator_now_ns() - start) * 1e-9;
            double guest = (double)(audio - start_audio) / 44100.0;
            printf("Fields %u..%u including GPU readback: %.3f s host, %.3f s guest, %.2fx real time\n",
                   first, fields - 1, elapsed, guest, guest / elapsed);
            if (report_fps && call_ns && guest > 0.0) {
                const unsigned deliveries = fields - first; /* One video callback checked per field. */
                const size_t samples = audio - start_audio;
                printf("Replay fields=%u deliveries=%u samples=%zu call_ns=%llu "
                       "uncapped_fps=%.3f guest_hz=%.3f changes=%u interval_samples=%zu",
                       deliveries, deliveries, samples, (unsigned long long)call_ns,
                       1e9 * deliveries / (double)call_ns, deliveries / guest,
                       transitions, samples - first_field_samples);
                if (samples > first_field_samples)
                    printf(" picture_changes_per_guest_second=%.3f",
                           44100.0 * transitions / (double)(samples - first_field_samples));
                putchar('\n');
            }
            printf("retro_run host time: p50 <= %.2f ms, p95 <= %.2f ms, peak %.2f ms\n",
                   operator_percentile_bound(&times, fields - first, 50),
                   operator_percentile_bound(&times, fields - first, 95), times.maximum_ns * 1e-6);
        }
        const char *result = frontend.messages ? frontend.firmware_message : "running";
        unsigned changed = 0;
        for (size_t sector = 0; sector < sizeof(start_card) / 128; ++sector)
            changed += memcmp(card + sector * 128, start_card + sector * 128, 128) != 0;
        printf("%s field %u: %s (%zu stereo frames, %ux%u, %u card sectors changed)\n",
               rom ? (frontend.bios_queries != bios_queries ? "Disc" : "Executable") : "Firmware", fields - 1, result, audio, operator_frame.width, operator_frame.height, changed);
        printf("PCM %s: %zu nonzero stereo frames, peak %u, hash %016llx\n",
               replay ? "sample" : "batch", operator_pcm.nonzero, operator_pcm.peak,
               (unsigned long long)operator_pcm.hash);
        if (frontend.messages)
            outcome = OPERATOR_HALTED;
        if (getenv("OBELISK_OPERATOR_END_STATE")) {
            uint8_t *saved = save_ps1_state();
            size_t size = core.retro_serialize_size();
            if (!replay) {
                final_state = saved;
                final_size = size;
            } else {
                CHECK(size == final_size && memcmp(final_state, saved, size) == 0);
                operator_file("OBELISK_OPERATOR_END_STATE", saved, size, true);
                free(saved);
            }
        }
        uint8_t *ram = ps1_ram();
        if (!replay) {
            write_operator_frame();
            operator_file("OBELISK_OPERATOR_CARD_OUT", card, sizeof(first_card), true);
            memcpy(first_card, card, sizeof(first_card));
            memcpy(snapshot, ram, PS1_RAM_SIZE);
            strcpy(first_message, result);
            first_fields = fields;
            first_audio = audio;
            first_pcm = operator_pcm.hash;
        } else {
            CHECK(fields == first_fields && audio == first_audio && strcmp(result, first_message) == 0);
            CHECK(operator_pcm.hash == first_pcm);
            CHECK(memcmp(snapshot, ram, PS1_RAM_SIZE) == 0);
            CHECK(memcmp(first_card, card, sizeof(first_card)) == 0);
        }
        core.retro_unload_game();
        check_storage(NULL);
    }
    free(checkpoint);
    free(final_state);
    free(snapshot);
    frontend.pad_script = false;
    frontend.analog = NULL;
    core.retro_set_controller_port_device(0, RETRO_DEVICE_JOYPAD);
    core.retro_deinit();
    vfs.firmware = false;
    return outcome;
}
