//! The ring of capture slots: the stage buffers, the capture thread, the copy
//! list and the copy fence behind `capture` and `give_back` (frame-build P6).
//!
//! Where the bytes are, and the hops this file makes (AGENTS.md, "Know your
//! copies"):
//!
//! 1. Title memory (PC). The title's CPU writes it.
//! 2. A run that lies in a part of our view that is open (`source::of`) is
//!    copied by the copy queue straight out of that buffer into the stage:
//!    one bus crossing, no CPU copy.
//! 3. A run with no opened part (private memory, a part not open yet, a run
//!    outside what was opened) is read into upload memory by one
//!    `copy_mapped` on the capture thread, then copied from there into the
//!    stage by the same list: one CPU copy, off the submitting thread, and
//!    one bus crossing.
//! 4. The stage (card memory) is read by the merge, card to card, in a list of
//!    the drawing queue that waits for `captured` to reach the capture's
//!    number (`submit.rs`, frame-build P8).
//!
//! Threads. [`capture`] runs on the submitting thread, under the submission
//! lock: it lays the runs out, resolves their sources while it holds
//! `crate::watch::title_memory_reading()` and hands the job to the capture
//! thread under the gate (`GATE.issue`). The capture thread
//! (`victory-image-capture`) does the memcpys, records and executes the copy
//! list and signals the fence, one job at a time in the order sent: a
//! capture's number is the order of its read of title memory against every
//! landing (`gate.rs`). [`give_back`] runs on the thread that learns the
//! merging submission has landed.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::pool::Pool;
use super::queue::CopyQueue;
use super::{GATE, STATS, Stream, source, stat};
use crate::host::{Host, Prelude, fail, name};
use crate::shadow::{ImageRun, Shadow};

/// The stage buffers kept for reuse: card memory, 256 MiB at most.
static STAGES: Pool<ID3D12Resource> = Pool::new(256 << 20);
/// The upload slots kept for reuse (a mapped buffer and its address): 64 MiB
/// at most.
static UPLOADS: Pool<(ID3D12Resource, usize)> = Pool::new(64 << 20);
/// Copy lists with their allocators, free to be reset.
static LISTS: Mutex<Vec<Prelude>> = Mutex::new(Vec::new());
/// Most free lists kept.
const LISTS_KEPT: usize = 64;

/// What the capture thread takes: everything one capture needs, so it
/// touches no state of the submitting thread. Every object is a clone (a
/// reference count): the owner is the [`Capture`].
struct Job {
    number: u64,
    /// A COPY-type allocator and list, closed; the thread resets them.
    list: Prelude,
    stage: ID3D12Resource,
    /// Source, offset in it, offset in the stage, bytes.
    copies: Vec<(ID3D12Resource, u64, u64, u64)>,
    /// Title address, offset in the upload slot, bytes.
    memcpys: Vec<(usize, u64, u64)>,
    /// The upload slot and the address it is mapped at.
    upload: Option<(ID3D12Resource, usize)>,
}

/// One capture, as the submission holds it until its merge has landed.
pub(in crate::host) struct Capture {
    /// The number the copy fence reaches when the stage is complete.
    pub number: u64,
    /// Card memory the runs were copied into, in plan order.
    pub stage: ID3D12Resource,
    /// Per copy of the plan, per run: bytes into the stage.
    pub offsets: Vec<Vec<u64>>,
    /// The stage's size (a pool bucket).
    stage_bytes: u64,
    /// Owned here, given back with the capture: the allocator may be reset
    /// only once the queue is done with it, which the merging submission's
    /// drawing fence says.
    list: Prelude,
    /// The upload slot, its mapping and its bucket.
    upload: Option<(ID3D12Resource, usize, u64)>,
}

/// One piece of a run, where its bytes come from.
enum Piece {
    /// Out of a buffer of ours placed over an opened part of our view.
    Card {
        source: ID3D12Resource,
        at: u64,
        stage: u64,
        len: u64,
    },
    /// By memcpy from title memory, then out of the upload slot.
    Memory { title: usize, stage: u64, len: u64 },
}

/// Adds a piece to `pieces`, joined to the last one when the two are one
/// stretch of the same source and of the stage (the cut at every 64 KiB line
/// of title memory would otherwise be one copy command each).
fn push(pieces: &mut Vec<Piece>, piece: Piece) {
    match (pieces.last_mut(), &piece) {
        (
            Some(Piece::Card {
                source: s0,
                at: a0,
                stage: g0,
                len: l0,
            }),
            Piece::Card {
                source: s1,
                at: a1,
                stage: g1,
                len: l1,
            },
        ) if s0.as_raw() == s1.as_raw() && *a0 + *l0 == *a1 && *g0 + *l0 == *g1 => {
            *l0 += *l1;
        }
        (
            Some(Piece::Memory {
                title: t0,
                stage: g0,
                len: l0,
            }),
            Piece::Memory {
                title: t1,
                stage: g1,
                len: l1,
            },
        ) if *t0 + *l0 as usize == *t1 && *g0 + *l0 == *g1 => {
            *l0 += *l1;
        }
        _ => pieces.push(piece),
    }
}

/// Lays runs out one after the other in the stage, in order: the offset of
/// each, per copy and per run, and the total. Every length must be a multiple
/// of 4 and not 0 (the merge reads dwords); `None` otherwise or on overflow.
fn layout(lens: &[Vec<usize>]) -> Option<(Vec<Vec<u64>>, u64)> {
    let mut total: u64 = 0;
    let mut offsets = Vec::with_capacity(lens.len());
    for runs in lens {
        let mut of_copy = Vec::with_capacity(runs.len());
        for &len in runs {
            if len == 0 || !len.is_multiple_of(4) {
                return None;
            }
            of_copy.push(total);
            total = total.checked_add(len as u64)?;
        }
        offsets.push(of_copy);
    }
    Some((offsets, total))
}

/// The capture thread's way in; set once by [`start`].
static SENDER: OnceLock<Sender<Job>> = OnceLock::new();

/// Starts the capture thread. Called by the start thread once the copy queue
/// is made (`image::start`); `false` if the thread could not be made, and the
/// image stays off.
pub(super) fn start(queue: &'static CopyQueue) -> bool {
    if SENDER.get().is_some() {
        return true;
    }
    let (sender, receiver) = std::sync::mpsc::channel::<Job>();
    let spawned = std::thread::Builder::new()
        .name("victory-image-capture".into())
        .spawn(move || capture_thread(queue, receiver));
    match spawned {
        Ok(_) => SENDER.set(sender).is_ok() || SENDER.get().is_some(),
        Err(e) => {
            tracing::warn!(error = %e, "no capture thread for the image: it stays off");
            false
        }
    }
}

/// Lays the runs of `plan` out in the stage, resolves where each is read from,
/// and enqueues the capture under the gate. Submitting thread, under the
/// submission lock, and not inside `crate::watch::title_memory_reading()` (it
/// is taken here).
///
/// `plan`: per copy, the runs of it that are stale (`Shadow::image_stale`).
/// Returns the capture and the streams that were on the gate's list when its
/// number was given (landings written before this capture reads title memory:
/// the prelude applies them). `None`: nothing to capture, a run that does not
/// lie in its copy, or the capture thread is not there; the gate is as it was
/// and the caller calls `Shadow::image_untaken` with the runs it gave.
///
/// A stage, a list or an upload slot that cannot be made ends the run
/// ([`fail`]): an imaged copy has no other way up.
pub(in crate::host) fn capture(
    host: &Host,
    plan: &[(Arc<Shadow>, Vec<ImageRun>)],
) -> Option<(Capture, Vec<Arc<Stream>>)> {
    // Each run as a stretch of title memory: its address and length.
    let mut spans: Vec<Vec<(usize, usize)>> = Vec::with_capacity(plan.len());
    for (shadow, runs) in plan {
        let (start, bytes) = shadow.span();
        let mut of_copy = Vec::with_capacity(runs.len());
        for run in runs {
            // The runs came from the copy's own walk; one that does not lie
            // in the copy is a bug upstream, and nothing is read from it.
            let inside = run
                .at
                .checked_add(run.len)
                .is_some_and(|end| end as u64 <= bytes);
            // The merge pairs stage dwords with the copy's dwords at `at`.
            if !inside || !run.at.is_multiple_of(4) {
                tracing::warn!(
                    at = run.at,
                    len = run.len,
                    bytes,
                    "a run of an imaged copy lies outside it: the capture is not made"
                );
                return None;
            }
            of_copy.push((start as usize + run.at, run.len));
        }
        spans.push(of_copy);
    }
    enqueue(host, &spans)
}

/// [`capture`] over title addresses. Kept apart so the tests can capture from
/// memory of their own.
fn enqueue(host: &Host, spans: &[Vec<(usize, usize)>]) -> Option<(Capture, Vec<Arc<Stream>>)> {
    // 1. The layout: one run after the other, in plan order.
    let lens: Vec<Vec<usize>> = spans
        .iter()
        .map(|runs| runs.iter().map(|r| r.1).collect())
        .collect();
    let (offsets, total) = layout(&lens).or_else(|| {
        tracing::warn!(
            "a run of an imaged copy is empty or not on 4 bytes: the capture is not made"
        );
        None
    })?;
    if total == 0 {
        return None;
    }
    // The stage, in the card's memory, a bucket of the pool.
    let Some((stage_bytes, stage)) = STAGES.take(total, |class| host.uav_buffer(class)) else {
        fail(format_args!(
            "no stage buffer of {total} bytes for the image's capture"
        ));
    };
    name(&stage, || "victory: the image's stage".into());
    // The list and its allocator, free ones first.
    let list = LISTS.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let Some(list) = list.or_else(|| super::queue::copy_list(&host.device)) else {
        fail(format_args!("no copy list for the image's capture"));
    };

    // 2. Where each run is read from. While this is held the title changes no
    // mapping, so the address `beside` gives is of the same pages the
    // title's address is.
    let mut pieces: Vec<Piece> = Vec::new();
    let part = source::part_bytes();
    {
        let _reading = crate::watch::title_memory_reading();
        for (copy, runs) in spans.iter().enumerate() {
            for (run, &(title, len)) in runs.iter().enumerate() {
                let stage_at = offsets[copy][run];
                // Our own address of the same pages, if the title's memory
                // there is one run of a section; private memory has none and
                // is never opened (its pages cannot be protected while a
                // heap stands on them, and the write watch protects them).
                let Some(ours) = crate::inplace::beside(title, len) else {
                    push(
                        &mut pieces,
                        Piece::Memory {
                            title,
                            stage: stage_at,
                            len: len as u64,
                        },
                    );
                    continue;
                };
                for (at, n) in source::cut(title, ours, len, part) {
                    let piece = match source::of(ours + at, n) {
                        Some((source, offset)) => Piece::Card {
                            source,
                            at: offset,
                            stage: stage_at + at as u64,
                            len: n as u64,
                        },
                        None => Piece::Memory {
                            title: title + at,
                            stage: stage_at + at as u64,
                            len: n as u64,
                        },
                    };
                    push(&mut pieces, piece);
                }
            }
        }
    }

    // 3. The upload slot for what goes by memcpy, laid out in the same order.
    let memory_bytes: u64 = pieces
        .iter()
        .map(|p| match p {
            Piece::Memory { len, .. } => *len,
            Piece::Card { .. } => 0,
        })
        .sum();
    let slot = if memory_bytes > 0 {
        let taken = UPLOADS.take(memory_bytes, |class| {
            host.upload_buffer(class)
                .map(|(buffer, at)| (buffer, at as usize))
        });
        let Some((class, (buffer, at))) = taken else {
            fail(format_args!(
                "no upload memory of {memory_bytes} bytes for the image's capture"
            ));
        };
        Some((buffer, at, class))
    } else {
        None
    };
    let mut copies = Vec::with_capacity(pieces.len());
    let mut memcpys = Vec::new();
    let mut slot_at = 0u64;
    for piece in pieces {
        match piece {
            Piece::Card {
                source,
                at,
                stage,
                len,
            } => copies.push((source, at, stage, len)),
            Piece::Memory { title, stage, len } => {
                // `slot` is there whenever a piece goes by memory.
                let Some((buffer, _, _)) = slot.as_ref() else {
                    continue;
                };
                memcpys.push((title, slot_at, len));
                copies.push((buffer.clone(), slot_at, stage, len));
                slot_at += len;
            }
        }
    }

    // 4. Under the gate: the number is given and the job is on its way
    // before any landing can be written.
    let mut capture = Capture {
        number: 0,
        stage: stage.clone(),
        offsets,
        stage_bytes,
        list: list.clone(),
        upload: slot.clone(),
    };
    let job = Job {
        number: 0,
        list,
        stage,
        copies,
        memcpys,
        upload: slot.map(|(buffer, at, _)| (buffer, at)),
    };
    let runs: u64 = spans.iter().map(|r| r.len() as u64).sum();
    let issued = GATE.issue(move |number| {
        let job = Job { number, ..job };
        SENDER.get().is_some_and(|sender| sender.send(job).is_ok())
    });
    let Some((number, landed)) = issued else {
        // The gate is as it was; what was taken goes back.
        give_back(capture);
        return None;
    };
    capture.number = number;
    STATS[stat::CAPTURES].fetch_add(1, Relaxed);
    STATS[stat::RUNS].fetch_add(runs, Relaxed);
    Some((capture, landed))
}

/// Puts a capture's stage, upload slot and list back in their pools. The
/// caller calls it only when the submission that merged from the capture has
/// landed (its drawing fence passed), so the list's allocator is free to
/// reset and no shader reads the stage.
pub(in crate::host) fn give_back(capture: Capture) {
    let Capture {
        stage,
        stage_bytes,
        list,
        upload,
        ..
    } = capture;
    STAGES.give(stage_bytes, stage);
    if let Some((buffer, at, class)) = upload {
        UPLOADS.give(class, (buffer, at));
    }
    let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    if lists.len() < LISTS_KEPT {
        lists.push(list);
    }
}

/// The capture thread, `victory-image-capture`: one job at a time, in the
/// order sent. A job that cannot be done ends the run: its number would
/// never be signalled and the merge waits for it.
fn capture_thread(queue: &'static CopyQueue, jobs: Receiver<Job>) {
    for job in jobs {
        let number = job.number;
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(queue, job)));
        match done {
            Ok(Ok(())) => {}
            Ok(Err(e)) => fail(format_args!("the image's capture {number} failed ({e})")),
            Err(_) => fail(format_args!(
                "the image's capture thread panicked in capture {number}"
            )),
        }
    }
}

/// One job, on the capture thread: the memcpys, then the copy list, then the
/// fence. Hops: title memory -> upload slot (CPU, only the runs with no
/// opened part), then upload slot or opened part -> stage (the bus).
fn run(queue: &CopyQueue, job: Job) -> windows::core::Result<()> {
    let mut memory = 0u64;
    if let Some((_, at)) = &job.upload {
        memory = memcpy(*at, &job.memcpys);
    }
    let total: u64 = job.copies.iter().map(|c| c.3).sum();
    let (allocator, list) = &job.list;
    // SAFETY: the list and allocator are ours, free (the last capture that
    // used them has landed) and closed; every source and the stage are live
    // buffers the job holds, and the ranges were laid out inside them.
    unsafe {
        allocator.Reset()?;
        list.Reset(allocator, None)?;
        for (source, from, to, len) in &job.copies {
            list.CopyBufferRegion(&job.stage, *to, source, *from, *len);
        }
        list.Close()?;
        // The stage may be made resident later (VICTORY_RESIDENT_LATER): the
        // queue waits for that before the copy runs.
        crate::host::before_send(&queue.queue);
        queue
            .queue
            .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
        queue.queue.Signal(&queue.captured, job.number)?;
    }
    STATS[stat::BYTES_MEMCPY].fetch_add(memory, Relaxed);
    STATS[stat::BYTES_CARD].fetch_add(total.saturating_sub(memory), Relaxed);
    Ok(())
}

/// Reads each of `memcpys` (title address, offset in the slot, bytes) into the
/// upload slot mapped at `slot`; returns the bytes. Pages that are not there
/// read as zeros (`copy_mapped`). Spread over the kept threads when there are
/// four or more and over 256 KiB together.
fn memcpy(slot: usize, memcpys: &[(usize, u64, u64)]) -> u64 {
    let total: u64 = memcpys.iter().map(|m| m.2).sum();
    if slot == 0 || memcpys.is_empty() {
        return 0;
    }
    if memcpys.len() >= 4 && total > 256 << 10 {
        let jobs = Arc::new(memcpys.to_vec());
        crate::shadow::wide_each(jobs.len(), move |i| {
            let (title, at, len) = jobs[i];
            // SAFETY: the slot holds the sum of the lengths, each at its own
            // offset, so the ranges are inside it and do not overlap.
            crate::host::copy_mapped(
                (slot + at as usize) as *mut u8,
                title as *const u8,
                len as usize,
                false,
            );
        });
    } else {
        for &(title, at, len) in memcpys {
            crate::host::copy_mapped(
                (slot + at as usize) as *mut u8,
                title as *const u8,
                len as usize,
                false,
            );
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::host;

    #[test]
    fn the_layout_puts_runs_one_after_the_other() {
        let lens = vec![vec![4096, 8, 64], vec![], vec![12]];
        let (offsets, total) = layout(&lens).unwrap();
        assert_eq!(offsets, vec![vec![0, 4096, 4104], vec![], vec![4168]]);
        assert_eq!(total, 4096 + 8 + 64 + 12);
        // No two runs overlap, every offset is on 4 bytes.
        let mut spans: Vec<(u64, u64)> = Vec::new();
        for (copy, runs) in lens.iter().enumerate() {
            for (run, &len) in runs.iter().enumerate() {
                assert_eq!(offsets[copy][run] % 4, 0);
                spans.push((offsets[copy][run], offsets[copy][run] + len as u64));
            }
        }
        spans.sort();
        assert!(spans.windows(2).all(|w| w[0].1 <= w[1].0));
        assert_eq!(layout(&[]), Some((vec![], 0)));
    }

    #[test]
    fn the_layout_refuses_runs_it_cannot_lay_out() {
        assert!(layout(&[vec![4, 0]]).is_none());
        assert!(layout(&[vec![4, 6]]).is_none());
        assert!(layout(&[vec![usize::MAX & !3, 8]]).is_none());
    }

    #[test]
    fn pieces_of_one_source_join_and_others_do_not() {
        let mut pieces = Vec::new();
        push(
            &mut pieces,
            Piece::Memory {
                title: 0x1000,
                stage: 0,
                len: 16,
            },
        );
        push(
            &mut pieces,
            Piece::Memory {
                title: 0x1010,
                stage: 16,
                len: 16,
            },
        );
        // Contiguous in title memory but not in the stage: a piece of its own.
        push(
            &mut pieces,
            Piece::Memory {
                title: 0x1020,
                stage: 64,
                len: 16,
            },
        );
        // Contiguous in the stage but not in title memory.
        push(
            &mut pieces,
            Piece::Memory {
                title: 0x9000,
                stage: 80,
                len: 16,
            },
        );
        assert_eq!(pieces.len(), 3);
        assert!(matches!(
            pieces[0],
            Piece::Memory {
                title: 0x1000,
                stage: 0,
                len: 32
            }
        ));
    }

    /// Three runs from memory of the test's own (no view of ours: the memcpy
    /// path) are in the stage byte for byte, and the gate and the fence agree.
    #[test]
    fn runs_from_private_memory_are_in_the_stage_byte_for_byte() {
        let Some(host) = host() else { return };
        let Some(copy) = super::super::queue::ensure(&host.device) else {
            return;
        };
        assert!(start(copy));
        let words: Vec<u32> = (0..40_000u32)
            .map(|i| i.wrapping_mul(0x9e37_79b9) ^ 0x5a5a_5a5a)
            .collect();
        let base = words.as_ptr() as usize;
        // Three runs in two copies: (word, count) each. Over 64 KiB together, so the
        // stage is not the made-ahead buffer other tests of the host count on.
        let picks = [
            vec![(10usize, 5000usize), (10_000, 12_000)],
            vec![(30_000, 9000)],
        ];
        let spans: Vec<Vec<(usize, usize)>> = picks
            .iter()
            .map(|runs| {
                runs.iter()
                    .map(|&(word, count)| (base + word * 4, count * 4))
                    .collect()
            })
            .collect();
        let (capture, _landed) = enqueue(host, &spans).expect("a capture");
        super::super::queue::wait(&copy.captured, capture.number);
        let mut rig = crate::inplace::Rig::new(&host.device).expect("a rig");
        for (copy_at, runs) in picks.iter().enumerate() {
            for (run_at, &(word, count)) in runs.iter().enumerate() {
                let got = rig
                    .fetch(&capture.stage, capture.offsets[copy_at][run_at], count * 4)
                    .expect("a fetch");
                let want: Vec<u8> = words[word..word + count]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .collect();
                assert_eq!(got, want, "copy {copy_at} run {run_at}");
            }
        }
        give_back(capture);
        // Nothing was asked of a thread that submits twice: a second capture
        // gets the next number.
        let (second, _) = enqueue(host, &spans[..1]).expect("a second capture");
        super::super::queue::wait(&copy.captured, second.number);
        give_back(second);
    }
}
