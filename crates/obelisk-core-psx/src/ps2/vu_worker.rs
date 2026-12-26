//! Run upcoming VIF1 launches on a private copy. The board still executes
//! every DMA grant, VIF command, GIF transfer and kick on the guest clock.
//! It never waits for the prediction thread during emulation.
use super::{Board, bus::LEAD_LIMIT, gif::Gif, vif::Vif};
use cpu_r5900::{
    Vu1,
    vu::{Preview, Vu1Cache},
};
use std::{
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
};

const SLOTS: usize = 64;
const MAX_BYTES: usize = 128 * 1024;
const MAX_CYCLES: u32 = 512 * 1024;

struct Job {
    vu: Box<Vu1>,
    vif: Vif,
    stream: Vec<u8>,
    generation: u64,
}

#[derive(Default)]
struct Prediction {
    generation: u64,
    position: (u64, u32),
    preview: Preview,
}

struct Predictor {
    cache: Box<Vu1Cache>,
    free: Receiver<Box<Prediction>>,
    ready: SyncSender<Box<Prediction>>,
}

impl Predictor {
    fn simulate(&mut self, job: &mut Job) {
        if job.stream.is_empty() {
            return;
        }
        let mut gif = Gif::default();
        let mut budget = MAX_CYCLES;
        let vu = &mut *job.vu;
        let vif = &mut job.vif;
        // A program already in flight supplies the initial register state.
        // Its start is not in this transfer, so publish only later launches.
        while vu.running && budget > 0 {
            let (n, result) = vu.run_cached(&mut self.cache, budget);
            if n == 0 || result.is_err() {
                return;
            }
            budget -= n;
        }
        for word in job.stream.as_chunks::<4>().0 {
            if budget == 0 || !vif.preview(vu, &mut gif, u32::from_le_bytes(*word)) {
                return;
            }
            while vu.running && budget > 0 {
                if vu.next_is_kick() {
                    // The live board alone sends the packet. Keep the
                    // shadow pipeline aligned even if this pair stalls.
                    match vu.step_cached(&mut self.cache) {
                        Ok(Some(_)) => vif.kicks = vif.kicks.wrapping_add(1),
                        Ok(None) => (),
                        Err(_) => return,
                    }
                    budget -= 1;
                    continue;
                }
                let Ok(mut result) = self.free.try_recv() else {
                    return;
                };
                let cycles = result
                    .preview
                    .predict(vu, &mut self.cache, budget.min(LEAD_LIMIT));
                result.position = (vif.launches, vif.kicks);
                result.generation = job.generation;
                // Even an exception must return the slot to the board.
                if self.ready.try_send(result).is_err() {
                    return;
                }
                match cycles {
                    Err(_) | Ok(0) => return,
                    Ok(n) => budget -= n,
                }
            }
        }
    }
}

pub(super) struct Worker {
    jobs: Option<SyncSender<Box<Job>>>,
    returned: Receiver<Box<Job>>,
    ready: Receiver<Box<Prediction>>,
    free: SyncSender<Box<Prediction>>,
    next: Option<Box<Prediction>>,
    generation: u64,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub(super) fn new() -> Option<Box<Self>> {
        // Exactly one snapshot and SLOTS results circulate. Sending never
        // needs to block, including during teardown with unconsumed work.
        let (jobs, input) = sync_channel::<Box<Job>>(1);
        let (ret, returned) = sync_channel(1);
        let (free, pool) = sync_channel(SLOTS);
        let (output, ready) = sync_channel(SLOTS);
        for _ in 0..SLOTS {
            free.try_send(Box::<Prediction>::default()).ok()?;
        }
        ret.try_send(Box::new(Job {
            vu: Box::default(),
            vif: Vif::default(),
            stream: Vec::with_capacity(MAX_BYTES),
            generation: 0,
        }))
        .ok()?;
        let handle = thread::Builder::new()
            .name("obelisk-vu1".into())
            .spawn(move || {
                let mut predictor = Predictor {
                    cache: Box::default(),
                    free: pool,
                    ready: output,
                };
                while let Ok(mut job) = input.recv() {
                    predictor.simulate(&mut job);
                    if ret.try_send(job).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Box::new(Self {
            jobs: Some(jobs),
            returned,
            free,
            ready,
            next: None,
            generation: 0,
            handle: Some(handle),
        }))
    }

    fn recycle(&self, result: Box<Prediction>) {
        let _ = self.free.try_send(result);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Board {
    pub(super) fn predicting(&self) -> bool {
        cfg!(any(test, feature = "ps2-debug")) && self.vu_worker.is_some()
    }

    pub(super) fn predict_vu1(&mut self, start: bool) {
        if self.lockstep()
            || self.vif[1].stalled()
            || self.vif[1].pending()
            || self.vif[1].launching()
        {
            return;
        }
        let Some(worker) = self.vu_worker.as_mut() else {
            return;
        };
        // Continue long chains after the previous batch has drained.
        if !start {
            if worker.next.is_none() {
                worker.next = worker.ready.try_recv().ok();
            }
            if worker.next.is_some() {
                return;
            }
        }
        let Ok(mut job) = worker.returned.try_recv() else {
            return;
        };
        self.dmac.preview_vif1(
            self.ram.as_slice(),
            self.scratch.as_slice(),
            &mut job.stream,
        );
        worker.generation = worker.generation.wrapping_add(1);
        job.generation = worker.generation;
        if !job.stream.is_empty() {
            job.vu.snapshot_from(&self.vu1);
            job.vif.clone_from(&self.vif[1]);
            #[cfg(feature = "ps2-metrics")]
            {
                self.metrics.vu_worker[0] += 1;
            }
        }
        // The returned job is the only one in circulation. The predictor
        // has finished writing this generation's result queue.
        if let Some(result) = worker.next.take() {
            worker.recycle(result);
        }
        while let Ok(result) = worker.ready.try_recv() {
            worker.recycle(result);
        }
        let _ = worker.jobs.as_ref().unwrap().try_send(job);
    }

    pub(super) fn take_vu1_prediction(&mut self, limit: u32) -> Option<u32> {
        let worker = self.vu_worker.as_mut()?;
        let position = (self.vif[1].launches, self.vif[1].kicks);
        for _ in 0..SLOTS {
            let result = worker
                .next
                .take()
                .or_else(|| worker.ready.try_recv().ok())?;
            if result.generation == worker.generation && result.position > position {
                worker.next = Some(result);
                return None;
            }
            if result.generation != worker.generation || result.position != position {
                worker.recycle(result);
                #[cfg(feature = "ps2-metrics")]
                {
                    self.metrics.vu_worker[4] += 1;
                }
                continue;
            }
            let cycles = result.preview.apply(&mut self.vu1, limit);
            worker.recycle(result);
            #[cfg(feature = "ps2-metrics")]
            if let Some(n) = cycles {
                self.metrics.vu_worker[1] += 1;
                self.metrics.vu_worker[2] += u64::from(n);
            } else {
                self.metrics.vu_worker[3] += 1;
            }
            return cycles;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ps2::Machine;
    use cpu_r5900::EeBus;
    use std::time::Duration;

    // One UNPACK, MSCAL and zero padding. The program loads the row
    // just written and stops before its first kick.
    const COMMANDS: [u32; 4] = [0x60010006, 41, 0x14000000, 0];

    fn launch() -> Box<Machine> {
        let mut m = Machine::new(None, 0).unwrap();
        let b = &mut m.board;
        b.vu_worker = Worker::new();
        let pairs = b.vu1.code_mut().as_chunks_mut::<8>().0;
        pairs.fill(0x000002ff_8000033cu64.to_le_bytes());
        pairs[2] = 0x000002ff_01e20006u64.to_le_bytes();
        pairs[8] = 0x000002ff_800006fcu64.to_le_bytes();
        for (n, word) in COMMANDS.into_iter().enumerate() {
            assert!(b.store(n as u32 * 4, 4, word.into()));
        }
        assert!(b.store(0x10009020, 4, 1));
        assert!(b.store(0x10009000, 4, 0x101));
        // Synchronize only in the test. Ensure we exercise the hit path
        // even on a single CPU or when a worker is slow to start.
        let w = b.vu_worker.as_mut().unwrap();
        w.next = Some(w.ready.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(b.vu1.quad(6), 0);
        assert!(!b.vu1.running);
        assert_eq!(b.dmac.reg(0x9020, None), 1);
        assert_eq!(b.take_vu1_prediction(32), None);
        m
    }

    #[test]
    fn launch_uses_prediction_only_if_actual_dma_data_matches() {
        for changed in [false, true] {
            let mut m = launch();
            let b = &mut m.board;
            if changed {
                assert!(b.store(4, 4, 42));
            }
            b.dmac.reg(0xe000, Some(1));
            b.service_dma(2);
            assert!(b.vu1.running);
            b.vu1.mark();
            let got = b.take_vu1_prediction(32);
            if changed {
                assert_eq!(got, None);
                assert_eq!(b.vu1.pc, 0);
                assert_eq!(b.vu1.run_to_kick(&mut b.vu1_cache, 32), (8, Ok(())));
            } else {
                assert_eq!(got, Some(8));
            }
            assert_eq!(b.vu1.vf[2], [41 + u32::from(changed); 4]);
            assert_eq!(b.vu1.pc, 8);
            assert!(b.vu1.next_is_kick());
            assert!(b.kick.is_none());
        }
    }

    #[test]
    fn pending_prediction_cannot_survive_a_reset_as_live_work() {
        let mut m = launch();
        m.reset();
        let b = &mut m.board;
        for word in COMMANDS {
            b.vif_word(1, word);
        }
        b.vu1.mark();
        assert_eq!(b.take_vu1_prediction(32), None);
        assert_eq!(b.vu1.pc, 0);
    }
}
