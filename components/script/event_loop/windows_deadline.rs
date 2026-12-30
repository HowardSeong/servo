/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Wake a crossbeam select for short deadlines without changing the system
//! clock period. The regular select deadline remains the fallback.

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CloseThreadpoolWait,
    CreateThreadpoolWait, CreateWaitableTimerExW, PTP_CALLBACK_INSTANCE, PTP_WAIT,
    SYNCHRONIZATION_SYNCHRONIZE, SetThreadpoolWait, SetWaitableTimer, TIMER_MODIFY_STATE,
    WaitForThreadpoolWaitCallbacks,
};

pub(crate) struct DeadlineTimer {
    timer: OwnedHandle,
    wait: PTP_WAIT,
    _sender: Arc<Sender<()>>,
    receiver: Receiver<()>,
}

unsafe extern "system" fn notify(
    _: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _: PTP_WAIT,
    _: u32,
) {
    // SAFETY: The sender allocation lives through callback completion. The
    // callback only posts a hint, never executes script or borrows the timer.
    let sender = unsafe { &*context.cast::<Sender<()>>() };
    let _ = sender.try_send(());
}

impl DeadlineTimer {
    pub(crate) fn new() -> Option<Self> {
        // SAFETY: No name or security descriptor. The new synchronization
        // timer is owned here and closed after detaching its wait.
        let handle = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                SYNCHRONIZATION_SYNCHRONIZE | TIMER_MODIFY_STATE,
            )
        };
        if handle.is_null() {
            return None;
        }
        let timer = unsafe { OwnedHandle::from_raw_handle(handle) };
        let (sender, receiver) = bounded(1);
        let sender = Arc::new(sender);
        // SAFETY: Drop drains queued callbacks before releasing this Arc.
        let wait = unsafe {
            CreateThreadpoolWait(Some(notify), Arc::as_ptr(&sender).cast_mut().cast(), null())
        };
        if wait == 0 {
            return None;
        }
        Some(Self {
            timer,
            wait,
            _sender: sender,
            receiver,
        })
    }

    pub(crate) fn arm(&self, deadline: Instant) -> Option<ArmedDeadline<'_>> {
        // A previous notification can race disarming. A stale wake is safe
        // because TimerScheduler checks the actual deadline before dispatch.
        let _ = self.receiver.try_recv();
        let delay = deadline.checked_duration_since(Instant::now())?;
        if delay.is_zero() || delay > Duration::from_millis(32) {
            return None;
        }
        // Negative relative due time in 100 ns units, rounded up.
        let due = -(delay.as_nanos().div_ceil(100) as i64);
        // SAFETY: Both handles remain live until the guard is dropped. The
        // kernel copies the due time and no APC callback is installed.
        unsafe {
            let handle = self.timer.as_raw_handle();
            if SetWaitableTimer(handle, &due, 0, None, null(), 0) == 0 {
                return None;
            }
            SetThreadpoolWait(self.wait, handle, null());
        }
        Some(ArmedDeadline(self))
    }

    fn disarm(&self) {
        // SAFETY: The handles belong to this timer, on the script thread.
        unsafe {
            SetThreadpoolWait(self.wait, null_mut(), null());
            CancelWaitableTimer(self.timer.as_raw_handle());
        }
    }
}

impl Drop for DeadlineTimer {
    fn drop(&mut self) {
        self.disarm();
        // SAFETY: No more callbacks can be submitted. Wait for any callback
        // using the sender before closing the wait and dropping the fields.
        unsafe {
            WaitForThreadpoolWaitCallbacks(self.wait, 1);
            CloseThreadpoolWait(self.wait);
        }
    }
}

pub(crate) struct ArmedDeadline<'a>(&'a DeadlineTimer);

impl ArmedDeadline<'_> {
    pub(crate) fn receiver(&self) -> &Receiver<()> {
        &self.0.receiver
    }
}

impl Drop for ArmedDeadline<'_> {
    fn drop(&mut self) {
        self.0.disarm();
    }
}
