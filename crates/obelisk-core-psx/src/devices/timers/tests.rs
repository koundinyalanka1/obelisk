use super::TimerReg::{Count, Mode, Target};
use super::*;

fn programmed(index: usize, target: u16, mode: u16) -> Timers {
    let mut timers = Timers::new(false, false);
    assert_eq!(timers.write(index, Target, target), 0);
    assert_eq!(timers.write(index, Mode, mode), 0);
    timers
}

#[test]
fn nonzero_system_target_is_visible_then_zero_occupies_two_ticks() {
    let mode = RESET_AT_TARGET | REPEAT | IRQ_TARGET;
    for index in 0..3 {
        for target in [1, 3, 10] {
            let mut timers = programmed(index, target, mode);
            for _ in 0..4 {
                for count in 1..=target {
                    let hit = count == target;
                    assert_eq!(timers.advance(1, 0), if hit { 0x10 << index } else { 0 });
                    assert_eq!(timers.read(index, Count), count);
                    let line = if hit { 0 } else { IRQ_INACTIVE };
                    assert_eq!(
                        timers.read(index, Mode),
                        mode | line | (u16::from(hit) << 11)
                    );
                    assert_eq!(timers.read(index, Mode), mode | line);
                }
                for _ in 0..2 {
                    assert_eq!(timers.advance(1, 0), 0);
                    assert_eq!(timers.read(index, Count), 0);
                    assert_eq!(timers.read(index, Mode), mode | IRQ_INACTIVE);
                }
            }
        }
    }
}

#[test]
fn zero_reset_holds_equality_without_an_interrupt_storm() {
    for shape in [0, TOGGLE] {
        let mode = RESET_AT_TARGET | IRQ_TARGET | IRQ_MAX | REPEAT | shape;
        let mut timers = programmed(0, 0, mode);
        assert_eq!(timers.irq_horizon(0x10), 1);
        assert_eq!(timers.advance(0, 0), 0);
        assert_eq!(timers.read(0, Mode), mode | IRQ_INACTIVE);
        assert_eq!(timers.advance(1, 0), 0x10);
        assert_eq!(timers.read(0, Mode), mode | HIT_TARGET);
        assert_eq!(timers.read(0, Mode), mode);
        let line = if shape == TOGGLE { 0 } else { IRQ_INACTIVE };
        for ticks in [1, 2, 99, u32::MAX] {
            assert_eq!(timers.irq_horizon(0x10), u32::MAX);
            assert_eq!(timers.advance(ticks, 0), 0);
            assert_eq!(timers.read(0, Count), 0);
            assert_eq!(timers.read(0, Mode), mode | line | HIT_TARGET);
            assert_eq!(timers.read(0, Mode), mode | line);
            assert_eq!(timers.write(0, Target, 0), 0);
        }
    }
}

#[test]
fn lowering_target_or_writing_count_past_it_requires_a_wrap() {
    let mode = IRQ_TARGET | IRQ_MAX | REPEAT | TOGGLE | RESET_AT_TARGET;
    for old_target in [2, 0xfffe] {
        let mut timers = programmed(2, old_target, mode);
        assert_eq!(timers.write(2, Count, 0xfffd), 0);
        assert_eq!(timers.write(2, Target, 2), 0);
        assert_eq!(timers.irq_horizon(0x40), 2);
        assert_eq!(timers.advance(2, 0), 0x40);
        assert_eq!(timers.read(2, Count), 0xffff);
        assert_eq!(timers.read(2, Mode), mode | HIT_MAX);
        assert_eq!(timers.advance(1, 0), 0);
        assert_eq!(timers.read(2, Count), 0);
        assert_eq!(timers.irq_horizon(0x40), 6);
        assert_eq!(timers.advance(2, 0), 0);
        assert_eq!(timers.read(2, Count), 2);
        assert_eq!(timers.read(2, Mode), mode | HIT_TARGET | IRQ_INACTIVE);
        assert_eq!(timers.advance(4, 0), 0x40);
        assert_eq!(timers.read(2, Mode), mode | HIT_TARGET);
    }
}

#[test]
fn coincident_ffff_sets_both_flags_but_toggles_only_once() {
    for reset in [0, RESET_AT_TARGET] {
        for enables in [IRQ_TARGET, IRQ_MAX, IRQ_TARGET | IRQ_MAX] {
            let mode = reset | enables | REPEAT | TOGGLE;
            let mut timers = programmed(1, 0xffff, mode);
            timers.write(1, Count, 0xfffe);
            assert_eq!(timers.advance(1, 0), 0x20);
            assert_eq!(timers.read(1, Count), 0xffff);
            assert_eq!(timers.read(1, Mode), mode | HIT_MAX | HIT_TARGET);
            let period = 65536 + u32::from(reset != 0);
            assert_eq!(timers.irq_horizon(0x20), 2 * period);
            assert_eq!(timers.advance(period, 0), 0);
            assert_eq!(
                timers.read(1, Mode),
                mode | IRQ_INACTIVE | HIT_MAX | HIT_TARGET
            );
            assert_eq!(timers.advance(2 * period, 0), 0x20);
            assert_eq!(
                timers.read(1, Mode),
                mode | IRQ_INACTIVE | HIT_MAX | HIT_TARGET
            );
        }
    }
}

#[test]
fn free_running_zero_and_ffff_are_adjacent_distinct_events() {
    let mode = IRQ_MAX | IRQ_TARGET | REPEAT | TOGGLE;
    let mut timers = programmed(0, 0, mode);
    assert_eq!(timers.advance(1, 0), 0x10);
    assert_eq!(timers.read(0, Count), 1);
    assert_eq!(timers.read(0, Mode), mode | HIT_TARGET);
    assert_eq!(timers.write(0, Count, 0xfffe), 0);
    assert_eq!(timers.advance(1, 0), 0);
    assert_eq!(timers.read(0, Mode), mode | HIT_MAX | IRQ_INACTIVE);
    assert_eq!(timers.advance(1, 0), 0x10);
    assert_eq!(timers.read(0, Count), 0);
    assert_eq!(timers.read(0, Mode), mode | HIT_TARGET);
}

#[test]
fn count_and_mode_rearm_one_shot_but_only_mode_clears_flags() {
    let mut timers = programmed(0, 3, IRQ_TARGET | RESET_AT_TARGET | TOGGLE);
    for restart in [Count, Mode] {
        assert_eq!(timers.advance(3, 0), 0x10);
        assert_eq!(timers.advance(123, 0), 0);
        assert_eq!(timers.irq_horizon(0x10), u32::MAX);
        assert_eq!(
            timers.read(0, Mode) & (IRQ_INACTIVE | HIT_TARGET),
            HIT_TARGET
        );
        assert_eq!(timers.write(0, Target, 3), 0);
        assert_eq!(timers.advance(5, 0), 0);
        let mode = IRQ_TARGET | RESET_AT_TARGET | TOGGLE;
        let value = if restart == Mode { mode | !WRITABLE } else { 0 };
        assert_eq!(timers.write(0, restart, value), 0);
        assert_eq!(timers.read(0, Count), 0);
        assert_eq!(timers.read(0, Target), 3);
        let flags = if restart == Count { HIT_TARGET } else { 0 };
        assert_eq!(timers.read(0, Mode), mode | IRQ_INACTIVE | flags);
        assert_eq!(timers.irq_horizon(0x10), 3);
    }
    assert_eq!(timers.advance(3, 0), 0x10);
    timers.write(0, Mode, u16::MAX);
    assert_eq!(timers.read(0, Mode), 0x07ff);
    assert_eq!(timers.read(0, Count), 0);
}

#[test]
fn one_shot_pulse_from_first_event_expires_even_if_last_tick_hits_again() {
    let mode = IRQ_TARGET | IRQ_MAX;
    let mut timers = programmed(2, 0, mode);
    timers.write(2, Count, 0xfffe);
    assert_eq!(timers.advance(2, 0), 0x40);
    assert_eq!(timers.read(2, Count), 0);
    assert_eq!(
        timers.read(2, Mode),
        mode | IRQ_INACTIVE | HIT_TARGET | HIT_MAX
    );
    assert_eq!(timers.advance(65536, 0), 0);
    assert_eq!(
        timers.read(2, Mode),
        mode | IRQ_INACTIVE | HIT_TARGET | HIT_MAX
    );
}

#[test]
fn writes_compare_on_new_equality_and_do_not_relatch_a_stable_level() {
    let mode = SYNC | IRQ_TARGET | REPEAT | TOGGLE;
    let mut timers = programmed(2, 0x8000, mode);
    assert_eq!(timers.write(2, Count, 0x8000), 0x40);
    assert_eq!(timers.read(2, Mode), mode | HIT_TARGET);
    assert_eq!(timers.write(2, Count, 0x8000), 0);
    assert_eq!(timers.write(2, Target, 0x8000), 0);
    assert_eq!(timers.advance(900, 0), 0);
    assert_eq!(timers.read(2, Mode), mode);
    assert_eq!(timers.write(2, Count, 0xffff), 0);
    assert_eq!(timers.read(2, Mode), mode);
    assert_eq!(timers.write(2, Target, 0xffff), 0);
    assert_eq!(timers.read(2, Mode), mode | IRQ_INACTIVE | HIT_TARGET);
    assert_eq!(timers.read(2, Count), 0xffff);
}

fn blank(timers: &mut Timers, index: usize, active: bool) -> u16 {
    if index == 0 {
        timers.hblank(active)
    } else {
        timers.vblank(active)
    }
}

#[test]
fn both_blank_gates_apply_each_mode_only_on_real_transitions() {
    for index in [0, 1] {
        for sync in 0..4 {
            let mode = SYNC | ((sync as u16) << 1);
            let mut timers = Timers::new(true, true);
            timers.write(index, Target, 100);
            timers.write(index, Mode, mode);
            timers.write(index, Count, 7);
            for (active, ticks, counts) in [
                (true, 5, [7, 12, 12, 7]),
                (false, 3, [10, 15, 12, 7]),
                (true, 2, [10, 2, 2, 9]),
                (false, 4, [14, 6, 2, 13]),
                (true, 1, [14, 1, 1, 14]),
            ] {
                assert_eq!(blank(&mut timers, index, active), 0);
                assert_eq!(blank(&mut timers, index, active), 0);
                assert_eq!(timers.advance(ticks, 0), 0);
                assert_eq!(timers.read(index, Count), counts[sync]);
                assert_eq!(timers.read(index, Mode), mode | IRQ_INACTIVE);
            }
            if sync == 3 {
                timers.write(index, Mode, mode);
                timers.advance(20, 0);
                assert_eq!(timers.read(index, Count), 0);
            }
        }
    }
}

#[test]
fn blank_resets_compare_and_hblank_can_assert_two_timer_bits_together() {
    let reset_on_entry = SYNC | (1 << 1) | RESET_AT_TARGET | IRQ_TARGET;
    let mut timers = programmed(0, 0, reset_on_entry);
    timers.write(0, Count, 7);
    timers.write(1, Target, 1);
    timers.write(1, Mode, EXTERNAL | IRQ_TARGET);
    assert_eq!(timers.hblank(true), 0x30);
    assert_eq!(timers.hblank(true), 0);
    assert_eq!(timers.read(0, Count), 0);
    timers.write(1, Target, 0);
    timers.write(1, Mode, reset_on_entry | EXTERNAL);
    timers.write(1, Count, 7);
    assert_eq!(timers.vblank(true), 0x20);
    assert_eq!(timers.vblank(true), 0);
    assert_eq!(timers.read(1, Count), 0);
}

#[test]
fn dot_and_hblank_clocks_reach_small_targets_and_respect_their_own_gates() {
    let mut timers = Timers::new(false, false);
    let mode = EXTERNAL | DIV8 | RESET_AT_TARGET | IRQ_TARGET | REPEAT | SYNC;
    for index in 0..2 {
        timers.write(index, Target, 1);
        timers.write(index, Mode, mode);
    }
    assert_eq!(timers.advance(100, 1), 0x10);
    assert_eq!(timers.read(0, Count), 1);
    assert_eq!(timers.read(0, Mode), mode | HIT_TARGET);
    assert_eq!(timers.advance(1, 0), 0);
    assert_eq!(timers.read(0, Mode), mode);
    assert_eq!(timers.read(1, Count), 0);
    assert_eq!(timers.hblank(true), 0x20);
    assert_eq!(timers.hblank(true), 0);
    assert_eq!(timers.read(1, Count), 1);
    assert_eq!(timers.read(1, Mode), mode | HIT_TARGET);
    assert_eq!(timers.advance(1, 5), 0);
    assert_eq!(timers.read(1, Mode), mode | IRQ_INACTIVE);
    assert_eq!(timers.read(1, Count), 0);
    assert_eq!(timers.read(0, Count), 1);
    assert_eq!(timers.read(0, Mode), mode | IRQ_INACTIVE);
    timers.vblank(true);
    timers.hblank(false);
    assert_eq!(timers.hblank(true), 0);
    assert_eq!(timers.read(1, Count), 0);
    timers.vblank(false);
    timers.hblank(false);
    assert_eq!(timers.advance(100, 1), 0);
    assert_eq!(timers.read(0, Count), 0);
    assert_eq!(timers.hblank(true), 0x20);
    assert_eq!(timers.read(1, Count), 1);
}

#[test]
fn div8_phase_runs_across_stops_and_mode_writes_and_pulse_lasts_one_cpu_tick() {
    for sync in 0..4 {
        let stopped = matches!(sync, 0 | 3);
        let mut timers = programmed(2, 1, SYNC | (sync << 1) | EXTERNAL | IRQ_TARGET);
        assert_eq!(timers.advance(7, 100), if stopped { 0 } else { 0x40 });
        assert_eq!(timers.read(2, Count), if stopped { 0 } else { 7 });
        let mode = DIV8 | EXTERNAL | IRQ_TARGET | RESET_AT_TARGET | REPEAT;
        timers.write(2, Mode, mode);
        assert_eq!(timers.irq_horizon(0x40), 1);
        assert_eq!(timers.advance(1, 0), 0x40);
        assert_eq!(timers.read(2, Count), 1);
        assert_eq!(timers.read(2, Mode), mode | HIT_TARGET);
        assert_eq!(timers.advance(1, 0), 0);
        assert_eq!(timers.read(2, Mode), mode | IRQ_INACTIVE);
        assert_eq!(timers.read(2, Count), 0);
        assert_eq!(timers.irq_horizon(0x40), 7);
        assert_eq!(timers.advance(6, 0), 0);
        assert_eq!(timers.advance(2, 0), 0x40);
        assert_eq!(timers.read(2, Mode), mode | IRQ_INACTIVE | HIT_TARGET);
    }
}

#[test]
fn horizons_mask_stopped_unreachable_and_deassertion_only_events() {
    let mode = DIV8 | SYNC | IRQ_MAX | RESET_AT_TARGET | REPEAT | TOGGLE;
    let mut timers = programmed(0, 60_000, mode);
    assert_eq!(timers.irq_horizon(0xffff), u32::MAX);
    timers.write(0, Count, 61_000);
    assert_eq!(timers.irq_horizon(0xffef), u32::MAX);
    assert_eq!(timers.irq_horizon(0x10), 4535);
    timers.hblank(true);
    assert_eq!(timers.irq_horizon(0x10), u32::MAX);
    timers.hblank(false);
    assert_eq!(timers.advance(4535, 0), 0x10);
    timers.write(0, Count, 61_000);
    assert_eq!(timers.irq_horizon(0x10), u32::MAX);
    assert_eq!(timers.advance(4535, 0), 0);
    timers.write(0, Mode, EXTERNAL | IRQ_TARGET);
    assert_eq!(timers.irq_horizon(0x10), 60_000);
    timers.write(1, Target, 1);
    timers.write(1, Mode, EXTERNAL | IRQ_TARGET);
    assert_eq!(timers.irq_horizon(0x20), u32::MAX);
    assert_eq!(timers.hblank(true), 0x20);
    timers.write(0, Mode, IRQ_TARGET | DIV8);
    timers.write(2, Target, 10_000);
    timers.write(2, Mode, IRQ_TARGET | DIV8);
    assert_eq!(timers.irq_horizon(0x50), 60_000);
    assert_eq!(timers.irq_horizon(0x40), 80_000 - (9070 & 7));
}

fn compare_registers(batch: &mut Timers, scalar: &mut Timers) {
    for index in 0..3 {
        assert_eq!(
            batch.irq_horizon(0x10 << index),
            scalar.irq_horizon(0x10 << index)
        );
        for reg in [Count, Target, Mode, Mode] {
            assert_eq!(
                batch.read(index, reg),
                scalar.read(index, reg),
                "{index}:{reg:?}"
            );
        }
    }
}

fn compare_batch(batch: &mut Timers, scalar: &mut Timers, start: u32, ticks: u32) {
    let end = start + ticks;
    let horizons = [0x10, 0x20, 0x40].map(|mask| batch.irq_horizon(mask));
    let edges = batch.advance(ticks, end / 3 - start / 3);
    let mut single_edges = 0;
    for clock in start + 1..=end {
        let edge = scalar.advance(1, u32::from(clock.is_multiple_of(3)));
        for (index, horizon) in horizons.iter().enumerate() {
            if edge & (0x10 << index) != 0 {
                assert!(*horizon <= clock - start);
            }
        }
        single_edges |= edge;
    }
    assert_eq!(edges, single_edges);
    compare_registers(batch, scalar);
}

#[test]
fn arithmetic_matches_single_ticks_across_modes_gates_and_partial_intervals() {
    for target in [0u16, 1, 2, 3, 0xfffe, 0xffff] {
        for reset in [0, RESET_AT_TARGET] {
            for irq in [IRQ_TARGET, IRQ_MAX, IRQ_TARGET | IRQ_MAX] {
                for shape in [0, REPEAT, TOGGLE, REPEAT | TOGGLE] {
                    let mode = reset | irq | shape;
                    let mut batch = Timers::new(false, true);
                    let mut scalar = Timers::new(false, true);
                    for timers in [&mut batch, &mut scalar] {
                        let gate = SYNC | ((target & 3) << 1);
                        for (i, (source, initial)) in [
                            (EXTERNAL | gate, 0xfffc),
                            (gate, target.wrapping_sub(1)),
                            (DIV8, 0xfffe),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            timers.write(i, Target, target);
                            timers.write(i, Mode, mode | source);
                            timers.write(i, Count, initial);
                        }
                    }
                    let mut start = 0;
                    for (ticks, hblank, vblank) in [
                        (1, false, false),
                        (0, true, true),
                        (9, true, false),
                        (2, false, false),
                        (77, false, true),
                        (32, true, true),
                        (15, false, false),
                        (419, false, false),
                    ] {
                        assert_eq!(batch.hblank(hblank), scalar.hblank(hblank));
                        assert_eq!(batch.vblank(vblank), scalar.vblank(vblank));
                        compare_batch(&mut batch, &mut scalar, start, ticks);
                        if ticks == 77 {
                            for (index, reg, data) in [
                                (0, Target, target.wrapping_add(1)),
                                (1, Mode, mode | EXTERNAL),
                                (2, Count, target.wrapping_sub(1)),
                            ] {
                                let edges = batch.write(index, reg, data);
                                assert_eq!(edges, scalar.write(index, reg, data));
                            }
                        }
                        start += ticks;
                    }
                }
            }
        }
    }
}

#[test]
fn several_full_wraps_match_single_ticks() {
    let mut batch = Timers::new(false, false);
    let mut scalar = Timers::new(false, false);
    for timers in [&mut batch, &mut scalar] {
        for (i, target) in [0xfffe, 0xffff, 0].into_iter().enumerate() {
            timers.write(i, Target, target);
            timers.write(i, Mode, REPEAT | TOGGLE | IRQ_MAX | IRQ_TARGET);
        }
    }
    compare_batch(&mut batch, &mut scalar, 0, 196_607);
    compare_batch(&mut batch, &mut scalar, 196_607, 1);
}

#[test]
fn maximum_delta_plus_a_partial_divider_does_not_overflow() {
    let mode = DIV8 | RESET_AT_TARGET | IRQ_TARGET | REPEAT | TOGGLE;
    let mut timers = programmed(2, 1, mode);
    assert_eq!(timers.advance(7, 0), 0);
    assert_eq!(timers.advance(u32::MAX, 0), 0x40);
    assert_eq!(timers.read(2, Count), 0);
    assert_eq!(timers.read(2, Mode), mode | HIT_TARGET | IRQ_INACTIVE);
    assert_eq!(timers.irq_horizon(0x40), 2);
    assert_eq!(timers.advance(2, 0), 0x40);
    assert_eq!(timers.read(2, Count), 1);
}

#[test]
fn maximum_delta_preserves_toggle_parity_and_flags() {
    for source in [0, EXTERNAL] {
        let mut timers = programmed(
            0,
            1,
            source | RESET_AT_TARGET | IRQ_TARGET | REPEAT | TOGGLE,
        );
        timers.write(1, Target, 0xffff);
        timers.write(1, Mode, IRQ_TARGET | IRQ_MAX | REPEAT | TOGGLE);
        timers.write(
            2,
            Mode,
            DIV8 | RESET_AT_TARGET | IRQ_TARGET | IRQ_MAX | REPEAT,
        );
        timers.write(2, Count, 0xfffd);
        assert_eq!(timers.advance(u32::MAX, u32::MAX), 0x70);
        assert_eq!(timers.read(0, Count), u16::from(source == EXTERNAL));
        let line = if source == EXTERNAL { IRQ_INACTIVE } else { 0 };
        assert_eq!(
            timers.read(0, Mode) & (HIT_TARGET | HIT_MAX | IRQ_INACTIVE),
            HIT_TARGET | line
        );
        assert_eq!(timers.read(1, Count), 0xffff);
        assert_eq!(timers.read(2, Count), 0);
        for index in [1, 2] {
            assert_eq!(
                timers.read(index, Mode) & 0x1c00,
                IRQ_INACTIVE | HIT_TARGET | HIT_MAX
            );
            assert_eq!(timers.read(index, Mode) & 0x1c00, IRQ_INACTIVE);
        }
        assert_eq!(timers.irq_horizon(0x40), u32::MAX);
    }
}
