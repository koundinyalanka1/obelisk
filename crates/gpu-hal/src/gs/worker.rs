//! GIF packets in order, for the rasterizer on a thread of its own. Only
//! that thread or the caller owns the rasterizer at any instant.
use super::{Quad, Raster, Reference, packet::Packet};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

/// Quadwords in a buffer.
const QUADS: usize = 2048;
// Texture uploads and a preceding draw can occupy many buffers at
// once. Keep these bursts off the producer's critical path.
const BUFFERS: usize = 64;
type Quads = Vec<Quad>;

// One buffer is always held by the producer. Every other buffer is
// either free, waiting for the worker, or being executed outside the lock.
#[derive(Default)]
struct Queue {
    free: Vec<Quads>,
    work: VecDeque<(Option<Packet>, Quads)>,
    raster: Option<Box<Raster>>,
    stopped: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    work: Condvar,
    recycled: Condvar,
}

impl Shared {
    fn run(&self) {
        let mut q = self.queue.lock().unwrap();
        loop {
            q = self
                .work
                .wait_while(q, |q| q.work.is_empty() && !q.stopped)
                .unwrap();
            if q.stopped {
                return;
            }
            let (restart, mut quads) = q.work.pop_front().unwrap();
            let mut raster = q.raster.take().unwrap();
            drop(q);
            #[cfg(feature = "ps2-metrics")]
            let start = std::time::Instant::now();
            raster.execute(restart, &mut quads);
            #[cfg(feature = "ps2-metrics")]
            {
                raster.activity.worker_ns += start.elapsed().as_nanos() as u64;
            }
            q = self.queue.lock().unwrap();
            q.raster = Some(raster);
            q.free.push(quads);
            self.recycled.notify_one();
        }
    }

    fn stop(&self) {
        // Wake either waiter even if the renderer unwound outside the lock.
        let mut q = self.queue.lock().unwrap_or_else(|err| err.into_inner());
        q.stopped = true;
        self.work.notify_one();
        self.recycled.notify_one();
    }

    fn wait_for_buffers(&self, count: usize) -> std::sync::MutexGuard<'_, Queue> {
        let q = self.queue.lock().unwrap();
        let q = self
            .recycled
            .wait_while(q, |q| q.free.len() < count && !q.stopped)
            .unwrap();
        assert!(!q.stopped, "graphics worker stopped");
        q
    }
}

pub(super) struct Worker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    restart: Option<Packet>,
    pending: Quads,
}

impl Raster {
    fn execute(&mut self, restart: Option<Packet>, quads: &mut Quads) {
        if let Some(packet) = restart {
            self.packet = packet;
        }
        self.unpack(quads);
        quads.clear();
    }
}

impl Worker {
    fn new() -> Option<Self> {
        let mut queue = Queue::default();
        queue.free.try_reserve_exact(BUFFERS).ok()?;
        queue.work.try_reserve_exact(BUFFERS - 1).ok()?;
        for _ in 0..BUFFERS {
            let mut quads = Quads::new();
            quads.try_reserve_exact(QUADS).ok()?;
            queue.free.push(quads);
        }
        let pending = queue.free.pop()?;
        let shared = Arc::new(Shared {
            queue: Mutex::new(queue),
            work: Condvar::new(),
            recycled: Condvar::new(),
        });
        let worker = shared.clone();
        let thread = thread::Builder::new()
            .name("obelisk-gs".into())
            .spawn(move || {
                if let Err(err) = std::panic::catch_unwind(|| worker.run()) {
                    worker.stop();
                    std::panic::resume_unwind(err);
                }
            })
            .ok()?;
        Some(Self {
            shared,
            thread: Some(thread),
            restart: None,
            pending,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Reference {
    /// May fail on a host without worker threads. The synchronous
    /// renderer is identical and remains available in that case.
    pub fn enable_threaded(&mut self) -> bool {
        if self.worker.is_none() {
            self.worker = Worker::new().map(Box::new);
        }
        self.worker.is_some()
    }

    #[inline]
    pub(super) fn submit(&mut self, mut quads: &[Quad]) {
        loop {
            let pending = &mut self.worker.as_mut().unwrap().pending;
            let room = QUADS - pending.len();
            let (part, rest) = quads.split_at(room.min(quads.len()));
            // Many come alone, and need no call to copy them.
            if let [quad] = part {
                pending.push(*quad);
            } else {
                pending.extend_from_slice(part);
            }
            if part.len() < room {
                return;
            }
            self.hand_over();
            quads = rest;
        }
    }

    /// Split the stream at a parser change. The worker applies that change
    /// in order, without synchronizing the rasterizer with the producer.
    pub(super) fn restart_packet(&mut self, packet: Packet) {
        if let Some(worker) = &self.worker {
            if !worker.pending.is_empty() {
                self.hand_over();
            }
            self.worker.as_mut().unwrap().restart = Some(packet);
        } else {
            self.raster.as_mut().unwrap().packet = packet;
        }
    }

    /// Queue the current buffer. Wait for another one only when the worker has
    /// fallen behind.
    #[cold]
    #[inline(never)]
    fn hand_over(&mut self) {
        let worker = self.worker.as_mut().unwrap();
        #[cfg(feature = "ps2-metrics")]
        let start = std::time::Instant::now();
        let mut q = worker.shared.wait_for_buffers(1);
        #[cfg(feature = "ps2-metrics")]
        {
            self.wait_ns[0] += start.elapsed().as_nanos() as u64;
        }
        if self.raster.is_some() {
            debug_assert!(q.raster.is_none());
            q.raster = self.raster.take();
        }
        let next = q.free.pop().unwrap();
        q.work.push_back((
            worker.restart.take(),
            std::mem::replace(&mut worker.pending, next),
        ));
        worker.shared.work.notify_one();
    }

    /// Take the rasterizer back once it has caught up.
    pub fn finish(&mut self) {
        if let Some(worker) = &mut self.worker {
            if self.raster.is_none() {
                #[cfg(feature = "ps2-metrics")]
                let start = std::time::Instant::now();
                let mut q = worker.shared.wait_for_buffers(BUFFERS - 1);
                #[cfg(feature = "ps2-metrics")]
                {
                    self.wait_ns[1] += start.elapsed().as_nanos() as u64;
                }
                self.raster = q.raster.take();
            }
            // Short lists and the final partial block need no round trip.
            #[cfg(feature = "ps2-metrics")]
            let start = std::time::Instant::now();
            self.raster
                .as_mut()
                .unwrap()
                .execute(worker.restart.take(), &mut worker.pending);
            #[cfg(feature = "ps2-metrics")]
            {
                self.raster.as_mut().unwrap().activity.tail_ns += start.elapsed().as_nanos() as u64;
            }
        }
    }

    pub(super) fn settled(&mut self) -> &mut Raster {
        self.finish();
        self.finished()
    }

    /// The rasterizer after [`Self::finish`]. Whoever has locked the device
    /// cannot wait here, because the worker may be waiting for the device.
    pub(super) fn finished(&mut self) -> &mut Raster {
        let idle = self.worker.as_ref().is_none_or(|w| w.pending.is_empty());
        self.raster
            .as_mut()
            .filter(|_| idle)
            .expect("finish the GS before you lock its device")
    }
}
