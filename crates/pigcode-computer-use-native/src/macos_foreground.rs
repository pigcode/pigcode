//! Observe the foreground across background window actions without reading user keystrokes.

use super::*;

#[repr(C)]
struct ProcBsdInfo {
    pbi_flags: u32,
    pbi_status: u32,
    pbi_xstatus: u32,
    pbi_pid: u32,
    pbi_ppid: u32,
    pbi_uid: u32,
    pbi_gid: u32,
    pbi_ruid: u32,
    pbi_rgid: u32,
    pbi_svuid: u32,
    pbi_svgid: u32,
    rfu_1: u32,
    pbi_comm: [u8; 16],
    pbi_name: [u8; 32],
    pbi_nfiles: u32,
    pbi_pgid: u32,
    pbi_pjobc: u32,
    e_tdev: u32,
    e_tpgid: u32,
    pbi_nice: i32,
    pbi_start_tvsec: u64,
    pbi_start_tvusec: u64,
}

unsafe extern "C" {
    fn proc_pidinfo(
        pid: i32,
        flavor: i32,
        arg: u64,
        buffer: *mut std::ffi::c_void,
        buffersize: i32,
    ) -> i32;
}

/// Reads the immutable kernel process start timestamp (µs since Unix epoch) via `PROC_PIDTBSDINFO`.
/// Unlike `NSRunningApplication::launchDate()`, this works for processes launched directly via
/// `fork`/`exec`, `cargo run`, CLI wrappers, or XPC view services where AppKit returns `nil`.
fn kernel_process_start_us(pid: i32) -> Option<u64> {
    const PROC_PIDTBSDINFO: i32 = 3;
    if pid <= 0 {
        return None;
    }
    let mut info = std::mem::MaybeUninit::<ProcBsdInfo>::zeroed();
    let expected = i32::try_from(std::mem::size_of::<ProcBsdInfo>()).ok()?;
    // SAFETY: `info` points to a valid `ProcBsdInfo` buffer of length `expected`.
    let written = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast::<std::ffi::c_void>(),
            expected,
        )
    };
    if written != expected {
        return None;
    }
    // SAFETY: `proc_pidinfo` initialized the entire `ProcBsdInfo` struct when `written == expected`.
    let info = unsafe { info.assume_init() };
    Some(
        info.pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcessInstance {
    pub(super) pid: i32,
    launch: u64,
}

impl ProcessInstance {
    pub(super) fn read(pid: i32) -> Option<Self> {
        objc2::rc::autoreleasepool(|_| {
            let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
            if app.isTerminated() {
                return None;
            }
            let launch = kernel_process_start_us(pid).or_else(|| {
                app.launchDate()
                    .map(|d| d.timeIntervalSince1970().to_bits())
            })?;
            Some(Self { pid, launch })
        })
    }

    pub(super) fn is_current(self) -> bool {
        Self::read(self.pid) == Some(self)
    }
}

#[derive(Clone, Copy)]
struct ForegroundSample {
    input_before: u64,
    frontmost: Option<ProcessInstance>,
    input_after: u64,
}

impl ForegroundSample {
    fn read() -> Self {
        let input_before = physical_input_epoch();
        let frontmost = frontmost_pid().and_then(ProcessInstance::read);
        let input_after = physical_input_epoch();
        Self {
            input_before,
            frontmost,
            input_after,
        }
    }
}

fn physical_input_epoch() -> u64 {
    const HID_SYSTEM_STATE: i32 = 1;
    // Mouse presses/releases, drags, key transitions, modifier changes and scrolling.
    const EVENTS: [u32; 13] = [1, 2, 3, 4, 6, 7, 10, 11, 12, 22, 25, 26, 27];
    EVENTS
        .into_iter()
        // SAFETY: only reads Quartz's aggregate hardware counters. No event contents are collected.
        .map(|kind| u64::from(unsafe { CGEventSourceCounterForEventType(HID_SYSTEM_STATE, kind) }))
        .sum()
}

#[derive(Debug, PartialEq, Eq)]
enum Finish {
    Preserved,
    RestoreOriginal,
    Yield,
}

pub(super) struct ForegroundGuard {
    original: ProcessInstance,
    input_epoch: u64,
    target_was_foreground: bool,
}

impl ForegroundGuard {
    pub(super) fn begin(target_pid: Option<i32>) -> Result<Self, BackendError> {
        Self::from_sample(ForegroundSample::read(), target_pid)
    }

    fn from_sample(
        sample: ForegroundSample,
        target_pid: Option<i32>,
    ) -> Result<Self, BackendError> {
        let original = sample.frontmost.ok_or_else(|| {
            BackendError::NotFound("无法确认用户当前的前台应用，已停止桌面操作".into())
                .before_delivery()
        })?;
        let target_was_foreground = target_pid == Some(original.pid);
        Ok(Self {
            original,
            // Keep the earliest sample. Input during the observation also vetoes restoration.
            input_epoch: sample.input_before,
            target_was_foreground,
        })
    }

    pub(super) fn verify_before_dispatch(&self) -> Result<(), BackendError> {
        self.verify_frontmost(frontmost_pid().and_then(ProcessInstance::read))
    }

    fn verify_frontmost(&self, frontmost: Option<ProcessInstance>) -> Result<(), BackendError> {
        if frontmost != Some(self.original) {
            return Err(BackendError::Execution(
                "用户的前台应用已变化，已停止发送后续桌面输入".into(),
            ));
        }
        Ok(())
    }

    fn finish_decision(&self, sample: ForegroundSample, target: Option<ProcessInstance>) -> Finish {
        if sample.frontmost == Some(self.original)
            && (!self.target_was_foreground
                || (sample.input_before == self.input_epoch
                    && sample.input_after == self.input_epoch))
        {
            // Typing and pointer activity in a separate app may continue throughout a background
            // action; for an already-foreground target, concurrent physical input yields control.
            Finish::Preserved
        } else if !self.target_was_foreground
            && target.is_some()
            && sample.frontmost == target
            && sample.input_before == self.input_epoch
            && sample.input_after == self.input_epoch
        {
            Finish::RestoreOriginal
        } else {
            Finish::Yield
        }
    }

    pub(super) fn finish(&self, target: Option<ProcessInstance>) -> Result<(), BackendError> {
        // Input posting is asynchronous. Give the receiver time to process a possible activation.
        std::thread::sleep(Duration::from_millis(60));
        self.finish_with(target, ForegroundSample::read, |original| {
            #[allow(deprecated)]
            let options = NSApplicationActivationOptions::ActivateIgnoringOtherApps;
            let activated = objc2::rc::autoreleasepool(|_| {
                let app =
                    NSRunningApplication::runningApplicationWithProcessIdentifier(original.pid);
                original.is_current() && app.is_some_and(|app| app.activateWithOptions(options))
            });
            activated
                && (0..6).any(|_| {
                    if frontmost_pid().and_then(ProcessInstance::read) == Some(original) {
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                    false
                })
        })
    }

    fn finish_with(
        &self,
        target: Option<ProcessInstance>,
        mut read: impl FnMut() -> ForegroundSample,
        restore: impl FnOnce(ProcessInstance) -> bool,
    ) -> Result<(), BackendError> {
        let interference = || {
            BackendError::Execution(
                "操作期间前台归属或真人输入发生变化，已交还控制。请观察结果后再决定是否重试".into(),
            )
        };
        match self.finish_decision(read(), target) {
            Finish::Preserved => return Ok(()),
            Finish::Yield => return Err(interference()),
            Finish::RestoreOriginal => {}
        }
        // Recheck as close to activation as possible. Never restore over a new user interaction.
        match self.finish_decision(read(), target) {
            Finish::Preserved => return Ok(()),
            Finish::Yield => return Err(interference()),
            Finish::RestoreOriginal => {}
        }
        if restore(self.original) {
            return Ok(());
        }
        Err(BackendError::Execution(
            "后台目标曾取得前台，无法安全恢复原应用。请先核对焦点和操作结果".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const EDITOR: ProcessInstance = ProcessInstance {
        pid: 8,
        launch: 100,
    };
    const TARGET: ProcessInstance = ProcessInstance {
        pid: 9,
        launch: 200,
    };

    fn sample(app: ProcessInstance, before: u64, after: u64) -> ForegroundSample {
        ForegroundSample {
            input_before: before,
            frontmost: Some(app),
            input_after: after,
        }
    }

    #[test]
    fn protects_foreground_editor_and_allows_authorized_foreground_target() {
        // Operating on an already-focused authorized target is permitted while still detecting
        // unexpected user focus switches away from that target.
        let fg_guard =
            ForegroundGuard::from_sample(sample(TARGET, 1, 1), Some(TARGET.pid)).unwrap();
        assert!(fg_guard.verify_frontmost(Some(TARGET)).is_ok());
        assert!(fg_guard.verify_frontmost(Some(EDITOR)).is_err());
        assert!(
            fg_guard
                .finish_with(
                    Some(TARGET),
                    || sample(TARGET, 1, 1),
                    |_| panic!("target stayed in front")
                )
                .is_ok()
        );
        assert!(
            fg_guard
                .finish_with(
                    Some(TARGET),
                    || sample(EDITOR, 1, 2),
                    |_| panic!("user switched away")
                )
                .is_err()
        );

        let guard = ForegroundGuard::from_sample(sample(EDITOR, 1, 2), Some(TARGET.pid)).unwrap();
        assert!(guard.verify_frontmost(Some(EDITOR)).is_ok());
        assert!(guard.verify_frontmost(Some(TARGET)).is_err());
        assert!(
            guard
                .finish_with(
                    Some(TARGET),
                    || sample(EDITOR, 3, 4),
                    |_| panic!("editor stayed in front")
                )
                .is_ok()
        );
    }

    #[test]
    fn restores_only_the_original_instance_without_new_user_input() {
        let guard = ForegroundGuard::from_sample(sample(EDITOR, 1, 1), Some(TARGET.pid)).unwrap();
        let count = Cell::new(0);
        let mut samples = [sample(TARGET, 1, 1), sample(TARGET, 1, 1)].into_iter();
        let result = guard.finish_with(
            Some(TARGET),
            || samples.next().unwrap(),
            |original| {
                assert_eq!(original, EDITOR);
                count.set(count.get() + 1);
                true
            },
        );
        assert!(result.is_ok());
        assert_eq!(count.get(), 1);

        let mut samples = [sample(TARGET, 1, 1), sample(TARGET, 1, 1)].into_iter();
        let failed_restore = guard.finish_with(Some(TARGET), || samples.next().unwrap(), |_| false);
        assert!(matches!(failed_restore, Err(BackendError::Execution(_))));

        let mut samples = [sample(TARGET, 1, 1), sample(TARGET, 1, 2)].into_iter();
        assert!(
            guard
                .finish_with(
                    Some(TARGET),
                    || samples.next().unwrap(),
                    |_| panic!("user typed")
                )
                .is_err()
        );
        let recycled = ProcessInstance {
            launch: TARGET.launch + 1,
            ..TARGET
        };
        assert!(
            guard
                .finish_with(
                    Some(TARGET),
                    || sample(recycled, 1, 1),
                    |_| panic!("different app")
                )
                .is_err()
        );
        assert!(
            guard
                .finish_with(
                    Some(TARGET),
                    || sample(
                        ProcessInstance {
                            pid: 10,
                            launch: 300
                        },
                        1,
                        1
                    ),
                    |_| panic!("user selected another app"),
                )
                .is_err()
        );
    }

    #[test]
    fn kernel_process_start_time_reads_current_process() {
        assert_eq!(std::mem::size_of::<ProcBsdInfo>(), 136);
        let pid = i32::try_from(std::process::id()).expect("pid fits i32");
        let t1 = kernel_process_start_us(pid).expect("current process start time");
        let t2 = kernel_process_start_us(pid).expect("stable start time");
        assert!(t1 > 0);
        assert_eq!(t1, t2);
        assert_eq!(kernel_process_start_us(0), None);
    }
}
