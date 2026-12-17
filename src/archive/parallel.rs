//! Small bounded worker pool shared by archive auto-selection backends.

use std::io::{self, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;

use super::{ArchiveError, Result};

/// Shared upper bound for 7z auto-selection candidates. The first finished
/// candidate publishes its archive size; slower candidates stop once their
/// output grows past that best size.
#[derive(Clone, Debug)]
pub(super) struct SharedSizeLimit {
    limit: Arc<AtomicU64>,
}

impl SharedSizeLimit {
    pub(super) fn new() -> Self {
        Self {
            limit: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }

    pub(super) fn update(&self, size: u64) {
        self.limit.fetch_min(size, Ordering::AcqRel);
    }

    pub(super) fn writer<W>(&self, inner: W) -> BestSizeWriter<W> {
        BestSizeWriter {
            inner,
            position: 0,
            limit: Arc::clone(&self.limit),
        }
    }
}

/// A `Write + Seek` adapter that rejects writes growing past the shared best
/// archive size while preserving the inner writer's position semantics.
pub(super) struct BestSizeWriter<W> {
    inner: W,
    position: u64,
    limit: Arc<AtomicU64>,
}

impl<W: Write> Write for BestSizeWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let buffer_len = u64::try_from(buffer.len())
            .map_err(|_| io::Error::other("write buffer exceeds platform limit"))?;
        let end = self
            .position
            .checked_add(buffer_len)
            .ok_or_else(|| io::Error::other("archive output offset overflow"))?;
        if end > self.limit.load(Ordering::Acquire) {
            return Err(io::Error::other("archive candidate exceeded the best size"));
        }
        let written = self.inner.write(buffer)?;
        let written_u64 = u64::try_from(written)
            .map_err(|_| io::Error::other("archive write size exceeds platform limit"))?;
        self.position = self
            .position
            .checked_add(written_u64)
            .ok_or_else(|| io::Error::other("archive output offset overflow"))?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for BestSizeWriter<W> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let position = self.inner.seek(position)?;
        self.position = position;
        Ok(position)
    }
}

/// Pick a bounded number of workers for a batch of independent jobs.
pub(super) fn available_workers(max_workers: usize) -> usize {
    let available = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(1);
    max_workers.max(1).min(available.max(1))
}

/// Run indexed jobs on a bounded set of scoped threads and return one slot per
/// index. A panic inside one job becomes an error for that job instead of
/// aborting the whole selection batch.
pub(super) fn run_parallel_jobs<T, F>(
    job_count: usize,
    workers: usize,
    job: F,
) -> Vec<Option<Result<T>>>
where
    T: Send,
    F: Fn(usize) -> Result<T> + Sync,
{
    let mut results = (0..job_count).map(|_| None).collect::<Vec<_>>();
    if job_count == 0 {
        return results;
    }

    let workers = workers.clamp(1, job_count);
    let next = AtomicUsize::new(0);
    let (sender, receiver) = mpsc::channel::<(usize, Result<T>)>();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let sender = sender.clone();
            let next = &next;
            let job = &job;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= job_count {
                        break;
                    }
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(index)))
                            .unwrap_or_else(|_| {
                                Err(ArchiveError::Message(format!(
                                    "并行压缩任务 #{index} 异常终止"
                                )))
                            });
                    if sender.send((index, result)).is_err() {
                        break;
                    }
                }
            });
        }
    });
    drop(sender);

    for (index, result) in receiver {
        if let Some(slot) = results.get_mut(index) {
            *slot = Some(result);
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_size_writer_stops_after_the_shared_limit_is_published() {
        let shared = SharedSizeLimit::new();
        let mut writer = shared.writer(io::Cursor::new(Vec::new()));
        writer.write_all(&[1_u8; 32]).unwrap();
        shared.update(16);
        assert!(writer.write_all(&[2_u8; 17]).is_err());
    }

    #[test]
    fn worker_pool_keeps_every_result_and_isolates_panics() {
        let results = run_parallel_jobs(5, 3, |index| {
            if index == 2 {
                panic!("injected worker failure");
            }
            Ok(index * 10)
        });

        assert_eq!(results.len(), 5);
        assert_eq!(results[0].as_ref().unwrap().as_ref().copied().ok(), Some(0));
        assert_eq!(
            results[1].as_ref().unwrap().as_ref().copied().ok(),
            Some(10)
        );
        assert!(results[2].as_ref().unwrap().is_err());
        assert_eq!(
            results[4].as_ref().unwrap().as_ref().copied().ok(),
            Some(40)
        );
    }
}
