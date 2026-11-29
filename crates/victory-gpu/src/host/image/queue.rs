//! The image's copy queue: a COPY queue of our own (made as
//! `Host::relay_copying` makes its own, at high priority) and its two fences.
//!
//! `captured` counts captures: a capture's copy list ends with a `Signal` of
//! its number, and the drawing queue waits for it before the prelude that
//! merges from the stage. `fetched` counts the landing's fetches of pairs
//! (`landing.rs`): the relay thread waits for them before it reads the
//! read-back buffer. Nothing here moves a byte; the lists that do are the
//! capture thread's and the relay thread's.
//!
//! Threads: made once by `ensure` (the start thread, never a thread that
//! submits); used by the capture thread, the relay thread and, to wait, the
//! submitting thread.

use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};

use super::gate;
use crate::host::{Prelude, name};

/// The queue and its fences.
pub(super) struct CopyQueue {
    pub queue: ID3D12CommandQueue,
    /// Signalled with the number of each capture when its copies are done.
    pub captured: ID3D12Fence,
    /// Signalled with a count of the landing's fetches when one is done.
    pub fetched: ID3D12Fence,
}

static QUEUE: OnceLock<Option<CopyQueue>> = OnceLock::new();

/// Makes the queue once (`start()` calls it, and tests with a device). A
/// failure is said once and leaves `None` for good: the image stays off.
pub(super) fn ensure(device: &ID3D12Device) -> Option<&'static CopyQueue> {
    QUEUE
        .get_or_init(|| {
            // SAFETY: plain object creation on a live device.
            let made = unsafe {
                (|| -> windows::core::Result<CopyQueue> {
                    let queue: ID3D12CommandQueue =
                        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_COPY,
                            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                            ..Default::default()
                        })?;
                    let captured: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                    let fetched: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                    name(&queue, || "victory: the image's copy queue".into());
                    name(&captured, || "victory: the image's captures".into());
                    name(&fetched, || "victory: the image's fetches".into());
                    Ok(CopyQueue {
                        queue,
                        captured,
                        fetched,
                    })
                })()
            };
            made.inspect_err(|e| {
                tracing::warn!(error = %e, "no copy queue for the image: it stays off");
            })
            .ok()
        })
        .as_ref()
}

/// The queue, `None` until [`ensure`] made it (or if it could not).
pub(super) fn get() -> Option<&'static CopyQueue> {
    QUEUE.get().and_then(|made| made.as_ref())
}

/// An allocator and a list of the COPY type, closed, for a capture or a
/// fetch. `None` (said) if the device refuses.
pub(super) fn copy_list(device: &ID3D12Device) -> Option<Prelude> {
    // SAFETY: plain object creation on a live device.
    let made = unsafe {
        (|| -> windows::core::Result<Prelude> {
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok((allocator, list))
        })()
    };
    made.inspect_err(|e| tracing::warn!(error = %e, "no copy list for the image"))
        .ok()
}

/// An event of the calling thread, made at its first wait and closed with the
/// thread.
struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is ours, made by `CreateEventW`, closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

thread_local! {
    static EVENT: Option<Event> = {
        // SAFETY: plain object creation; an auto-reset event, not signalled.
        unsafe { CreateEventW(None, false, false, None) }.ok().map(Event)
    };
}

/// Returns when `fence` has reached `value`: `SetEventOnCompletion` on an event
/// of the calling thread, then the wait. Any thread.
pub(super) fn wait(fence: &ID3D12Fence, value: u64) {
    // SAFETY: a plain query on a live fence.
    if unsafe { fence.GetCompletedValue() } >= value {
        return;
    }
    let waited = EVENT.with(|event| {
        let Some(event) = event else { return false };
        // SAFETY: the event outlives the wait (it is the thread's own); a
        // value already reached sets the event at once.
        unsafe {
            if fence.SetEventOnCompletion(value, event.0).is_err() {
                return false;
            }
            WaitForSingleObject(event.0, INFINITE);
        }
        true
    });
    if !waited {
        // No event of ours: a null handle makes the call itself block until
        // the value is reached.
        // SAFETY: a plain call on a live fence.
        if let Err(e) = unsafe { fence.SetEventOnCompletion(value, HANDLE::default()) } {
            tracing::warn!(error = %e, value, "the image's fence could not be waited for");
        }
    }
}

impl gate::Clock for CopyQueue {
    fn reached(&self) -> u64 {
        // SAFETY: a plain query on a live fence.
        unsafe { self.captured.GetCompletedValue() }
    }

    fn wait(&self, value: u64) {
        wait(&self.captured, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::host;
    use windows::core::Interface;

    /// A fence signalled from a queue reaches its values in order and `wait`
    /// returns for each; the clock reads the same fence.
    #[test]
    fn captured_fence_is_waited_for_and_read() {
        let Some(host) = host() else { return };
        let Some(copy) = ensure(&host.device) else {
            return;
        };
        assert!(get().is_some());
        // The process-wide fences are never signalled here: `GATE` numbers
        // captures from 1 and a fence moved by a test would run ahead of it.
        // A fence of this test's own is signalled from the queue instead.
        // SAFETY: plain creation and signals on a live device, queue and fence.
        let own: ID3D12Fence = unsafe {
            host.device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("a fence")
        };
        unsafe {
            copy.queue.Signal(&own, 1).unwrap();
            copy.queue.Signal(&own, 2).unwrap();
        }
        wait(&own, 2);
        // SAFETY: a plain query on a live fence.
        assert!(unsafe { own.GetCompletedValue() } >= 2);
        // The clock reads the shared fence and nothing else.
        // SAFETY: a plain query on a live fence.
        assert_eq!(gate::Clock::reached(copy), unsafe {
            copy.captured.GetCompletedValue()
        });
        // A list of the COPY type comes closed and runs empty.
        let (allocator, list) = copy_list(&host.device).expect("a copy list");
        // SAFETY: the list is closed and idle; the queue and fence are ours.
        unsafe {
            allocator.Reset().unwrap();
            list.Reset(&allocator, None).unwrap();
            list.Close().unwrap();
            copy.queue
                .ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            copy.queue.Signal(&own, 3).unwrap();
        }
        wait(&own, 3);
    }
}
