//! Ordered GIF work. Only the worker or the caller owns the rasterizer at
//! any instant. GPU handles and frontend callbacks stay on the caller.
use super::{Raster, Reference};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

pub(super) const IMAGE: u8 = 128;
const WORDS: usize = 2048;
// Texture uploads and a preceding draw can occupy many buffers at
// once. Keep these bursts off the producer's critical path. Commands
// are passed by value, so no reference to an unaligned field escapes.
const BUFFERS: usize = 64;
#[derive(Clone, Copy)]
#[repr(C, packed)]
struct Command {
    id: u8,
    value: u64,
}
type Commands = Vec<Command>;

// One buffer is always held by the producer. Every other buffer is
// either free, waiting for the worker, or being executed outside the lock.
#[derive(Default)]
struct Queue {
    free: Vec<Commands>,
    draws: VecDeque<Commands>,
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
                .wait_while(q, |q| q.draws.is_empty() && !q.stopped)
                .unwrap();
            if q.stopped {
                return;
            }
            let mut commands = q.draws.pop_front().unwrap();
            let mut raster = q.raster.take().unwrap();
            drop(q);
            #[cfg(feature = "ps2-metrics")]
            let start = std::time::Instant::now();
            raster.execute(&mut commands);
            #[cfg(feature = "ps2-metrics")]
            {
                raster.activity.worker_ns += start.elapsed().as_nanos() as u64;
            }
            q = self.queue.lock().unwrap();
            q.raster = Some(raster);
            q.free.push(commands);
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
    pending: Commands,
}

impl Raster {
    #[inline]
    fn command(&mut self, id: u8, v: u64) {
        if id == IMAGE {
            #[cfg(feature = "ps2-metrics")]
            {
                self.activity.upload_words += 1;
            }
            self.upload(v);
        } else {
            self.reg(usize::from(id), v);
        }
    }
    fn execute(&mut self, commands: &mut Commands) {
        for &Command { id, value } in commands.iter() {
            self.command(id, value);
        }
        commands.clear();
    }
}

impl Worker {
    fn new() -> Option<Self> {
        let mut queue = Queue::default();
        queue.free.try_reserve_exact(BUFFERS).ok()?;
        queue.draws.try_reserve_exact(BUFFERS - 1).ok()?;
        for _ in 0..BUFFERS {
            let mut commands = Commands::new();
            commands.try_reserve_exact(WORDS).ok()?;
            queue.free.push(commands);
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
    pub(super) fn submit(&mut self, id: u8, value: u64) {
        if let Some(worker) = &mut self.worker {
            worker.pending.push(Command { id, value });
            if worker.pending.len() == WORDS {
                // Wait for a recycled buffer only when the worker falls behind.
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
                q.draws
                    .push_back(std::mem::replace(&mut worker.pending, next));
                worker.shared.work.notify_one();
            }
        } else {
            self.raster.as_mut().unwrap().command(id, value);
        }
    }

    pub(super) fn finish(&mut self) {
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
            self.raster.as_mut().unwrap().execute(&mut worker.pending);
            #[cfg(feature = "ps2-metrics")]
            {
                self.raster.as_mut().unwrap().activity.tail_ns += start.elapsed().as_nanos() as u64;
            }
        }
    }
}
