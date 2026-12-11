# When the guest needs a texture timing result

A textured draw has two results. One is the change to VRAM. The other is the time at which the emulated GPU can accept or complete later work. In the exact GPU-timing experiment, cache misses, palette loads and transparent pixels affected that second result. Asking the host GPU for every duration forced the emulated CPU to wait for short native submissions.

## Eager and deferred collection

The deferred path groups up to 2,048 command/cache entries, 4,096 spans and 32,767 covered pixels per ordered dispatch. Bounds on the completion time let the CPU answer some busy/idle questions immediately. A FIFO retirement, a conflicting GP0 or status observation, or a dependency on the pixels can make progress depend on an exact result. Field publication and save states can also require synchronization. [Timing profile and observer](ps1-texture-timing-profile.zip)

| Average per field across 25 Mac Metal scenes | Historical control | Eager GPU timing | Deferred GPU timing |
|---|---:|---:|---:|
| Draw/fill/copy submissions | 3.32 | 33.47 | 22.89 |
| Wall time (ms) | 5.92 | 11.60 | 10.04 |
| Host time inside fence waits (ms) | 0.70 | 6.44 | 4.91 |

Deferral reduced submissions. It still encountered unfinished native work on 21.43 of 21.69 mid-field timing collections per field. Those waits consumed 4.55 ms per field on this host. The observer counted command-buffer state just before the wait. The C frontend also included synchronous field readback. [Per-game counters and timings](ps1-deferred-timing.csv)

## Address-only trial

A second prototype computed source cache tags and palette transitions from UV addresses on the CPU. It charged each covered pixel as written, including transparent texels. Actual rendering still sampled texels and respected the guest cache. The timing dependency disappeared in the measured FIFO, GP0 and GPU status categories. Wall time increased in all 25 Metal scenes, by 24.6% on the corpus mean. Rendering still involved staging, publication and fences. [Trial patches](ps1-address-timing-trial.zip) · [Sync audit](ps1-address-sync-audit.csv)

The clock change could also alter gameplay. At the same checkpoint Tekken 3 reached a different opponent and stage on the address-only clock. Inspect cold boot, restored scene, stereo audio and ending state against a reference running the same guest clock. A matching texture implementation cannot establish that a new clock preserves a game's trajectory. [Cold and restored comparisons](ps1-address-timing.csv) · [Resident VRAM follow-up](ps1-resident-vram.md)
