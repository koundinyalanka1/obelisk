/* Shared libretro session, synthetic EE/VU program and IOP reset ROM. */
static bool ps2_disc, ps2_field;
static void RETRO_CALLCONV ps2_video(const void *data, unsigned w, unsigned h, size_t pitch)
{
    CHECK(frame.active && !frame.videos && w == 640 && h == 448 && pitch == w * 4);
    CHECK(data && data != RETRO_HW_FRAME_BUFFER_VALID);
    const uint32_t *pixels = data;
    for (unsigned y = 0; y < h; y++) {
        unsigned row = ps2_field ? y / 2 : y;
        for (unsigned x = 0; x < w; x++) {
            uint32_t color = 0;
            if (!ps2_disc) {
                if (x < 16 && row < 16) color = 0xab5634;
                if (x >= 4 && row >= 4 && x + row < 24)
                    color = color ? 0xd52b1a : 0x7f0000;
                if (row == (ps2_field ? 223u : 447u) && x >= 607) color = 0x00ff00;
            }
            if ((pixels[y * w + x] & 0xffffff) != color) {
                fprintf(stderr, "GS mismatch at %u,%u expected %06x got %08x\n",
                        x, y, color, pixels[y * w + x]);
                CHECK(false);
            }
        }
    }
    ++frame.videos;
}

static size_t RETRO_CALLCONV ps2_audio(const int16_t *data, size_t frames)
{
    if (!ps2_disc)
        return audio_batch(data, frames);
    CHECK(frame.active && frontend.batch && data && frames > 0);
    CHECK(frames <= frame.expected_audio_frames - frame.audio_frames);
    bool heard = false;
    for (size_t i = 0; i < frames; ++i) {
        CHECK(data[2 * i] == data[2 * i + 1]);
        heard |= data[2 * i] != 0;
    }
    CHECK(heard);
    frame.audio_frames += frames;
    return frames;
}

static void check_ps2(void)
{
    if (vfs.mode != VFS_AVAILABLE || !frontend.allow_no_game || !frontend.batch || !frontend.allow_xrgb)
        return;
    set_video_callback(ps2_video);
    core.retro_set_audio_sample_batch(ps2_audio);
    frontend.filter = NULL;
    frontend.may_map_ram = true;
    const char *paths[] = { FIXTURE("ntsc.elf"), FIXTURE("pal.elf"), FIXTURE("ps2.iso"),
                            FIXTURE("ps2.chd"), FIXTURE("ps2-discs.m3u"), FIXTURE("ps2-us.iso") };
    for (unsigned i = 0; i < sizeof(paths) / sizeof(paths[0]); ++i) {
        scenario = paths[i];
        ps2_disc = i >= 2;
        ps2_field = i == 1;
        vfs.ps2 = ps2_disc;
        frontend.system_dir = ps2_disc ? FIXTURE("") : NULL;
        frontend.ps2_bios = i == 5 ? "strict_region" : NULL;
        struct retro_game_info game = { .path = scenario };
        begin_io(scenario);
        CHECK(core.retro_load_game(&game));
        struct retro_system_av_info av = {0};
        core.retro_get_system_av_info(&av);
        CHECK(av.timing.sample_rate == 48000 && av.timing.fps == 60000.0 / 1001.0);
        CHECK(av.geometry.max_width == 1280 && av.geometry.max_height == 1024);
        CHECK(core.retro_get_memory_size(RETRO_MEMORY_SYSTEM_RAM) == 32u << 20);
        CHECK(core.retro_get_memory_size(RETRO_MEMORY_SAVE_RAM) == 8u << 20);
        uint8_t *ram = core.retro_get_memory_data(RETRO_MEMORY_SYSTEM_RAM);
        uint8_t *card = core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM);
        CHECK(ram && card && !memcmp(card, "Sony PS2 Memory Card Format", 27));
        if (i == 2) {
            /* The VFS callback reenters reset while the session awaits CDVD. */
            vfs.fault = RESET_DURING_STREAM;
            frame = (struct frame){ .active = true };
            core.retro_run();
            frame.active = false;
            CHECK(vfs.fault == NORMAL_IO && !frame.videos && !frame.audio_frames);
            CHECK(ram == core.retro_get_memory_data(RETRO_MEMORY_SYSTEM_RAM));
        }
        frontend.expect_av_infos = i == 1;
        run_frame(800);
        CHECK(core.retro_get_region() == (i == 1 ? RETRO_REGION_PAL : RETRO_REGION_NTSC));
        if (ps2_disc) {
            if (i == 4) {
                CHECK(frontend.disks.get_num_images() == 2);
                CHECK(!memcmp(ram + 4096, "\0\xff\xff\xff", 4));
                CHECK(!memcmp(ram + 4100, "\1CD0", 4));
            } else {
                CHECK(!memcmp(ram + 4096, "\x20\x03\x00\x10", 4));
                CHECK(!memcmp(ram + 4104, "\1CD0", 4));
            }
            CHECK(frontend.disks.set_eject_state(true));
            if (i == 4) CHECK(frontend.disks.set_image_index(1));
            if (i == 5) {
                struct retro_game_info unknown = { .path = FIXTURE("ps2.iso") };
                CHECK(!frontend.disks.replace_image_index(0, &unknown));
            }
            CHECK(frontend.disks.set_eject_state(false));
            if (i == 4) {
                CHECK(frontend.disks.get_image_index() == 1);
                core.retro_reset();
                run_frame(800);
                CHECK(!memcmp(ram + 4096, "\x20\x03\x00\x10", 4));
                CHECK(!memcmp(ram + 4104, "\1CD0", 4));
            }
        } else {
            CHECK(ram[4096] == 1 && ram[4097] == 1 && ram[0x100fff] == 0);
            CHECK(((uint8_t *)frontend.mapped_scratch)[1] == 1);
            if (i == 1) CHECK(frame.av.timing.fps == 50.0);
#ifdef OBELISK_VULKAN_PROBE
            if (i == 0) probe_vk_recreate();
#endif
            run_frame(i == 1 ? 960 : 801);
        }
        if (i == 0) {
            size_t size = core.retro_serialize_size();
            CHECK(size == 48u << 20);
            uint8_t *state = malloc(size);
            uint8_t *copy = malloc(size);
            CHECK(state && copy && core.retro_serialize(state, size));
            CHECK(!memcmp(state, "OBLKPS2\0", 8));
            CHECK(!core.retro_unserialize(state, size - 1));
            state[74] ^= 1;
            ram[4096] = 77;
            CHECK(!core.retro_unserialize(state, size) && ram[4096] == 77);
            state[74] ^= 1;
            CHECK(core.retro_unserialize(state, size) && ram[4096] == 1);
            CHECK(core.retro_serialize(copy, size) && !memcmp(copy, state, size));
            free(copy);
            free(state);
            run_frame(801);
            core.retro_reset();
            CHECK(ram == core.retro_get_memory_data(RETRO_MEMORY_SYSTEM_RAM) && !ram[4096]);
            CHECK(card == core.retro_get_memory_data(RETRO_MEMORY_SAVE_RAM));
            run_frame(800);
        }
        core.retro_unload_game();
        end_io();
        check_storage(NULL);
    }
    if (!frontend.vk_option) {
        /* No disc. Strict region applies only to discs with product codes. */
        frontend.no_game = "ps2";
        scenario = FIXTURE("PS2_BIOS.bin");
        begin_io(scenario);
        CHECK(core.retro_load_game(NULL));
        CHECK(core.retro_get_memory_size(RETRO_MEMORY_SYSTEM_RAM) == 32u << 20);
        CHECK(io.bytes == (4u << 20) + 1024);
        run_frame(800);
        core.retro_unload_game();
        end_io();
        check_storage(NULL);
        frontend.no_game = NULL;
    }
    vfs.ps2 = false;
    frontend.ps2_bios = NULL;
    frontend.system_dir = NULL;
    frontend.may_map_ram = false;
    set_video_callback(video);
    core.retro_set_audio_sample_batch(audio_batch);
    puts("PS2: ELF, DMA/VIF1/VU1/GIF, NTSC/PAL, ROM0, IOP CDVD, SPU2 stereo, ISO/CHD, CD/DVD swap and state replay passed");
}
