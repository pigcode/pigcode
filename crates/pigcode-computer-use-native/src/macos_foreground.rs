//! Observe the foreground across background window actions without reading user keystrokes.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcessInstance {
    pub(super) pid: i32,
    launch: u64,
}

impl ProcessInstance {
    pub(super) fn read(pid: i32) -> Option<Self> {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
        if app.isTerminated() {
            return None;
        }
        Some(Self {
            pid,
            launch: app.launchDate()?.timeIntervalSince1970().to_bits(),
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
            BackendError::NotFound("无法确认用户当前的前台应用，已停止后台操作".into())
                .before_delivery()
        })?;
        if target_pid == Some(original.pid) {
            return Err(background_target_required());
        }
        Ok(Self {
            original,
            // Keep the earliest sample. Input during the observation also vetoes restoration.
            input_epoch: sample.input_before,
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
        if sample.frontmost == Some(self.original) {
            // Typing and pointer activity in a separate app may continue throughout the action.
            Finish::Preserved
        } else if target.is_some()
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
            let app = NSRunningApplication::runningApplicationWithProcessIdentifier(original.pid);
            let activated = original.is_current()
                && app.is_some_and(|app| {
                    app.activateWithOptions(NSApplicationActivationOptions::empty())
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
            return Err(BackendError::Execution(
                "后台目标曾取得前台，已恢复原应用。请核对操作结果后再继续".into(),
            ));
        }
        Err(BackendError::Execution(
            "后台目标曾取得前台，无法安全恢复原应用。请先核对焦点和操作结果".into(),
        ))
    }
}

pub(super) fn background_target_required() -> BackendError {
    BackendError::PermissionDenied("目标应用正在前台使用，请选择后台应用及其窗口".into())
        .before_delivery()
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
    fn protects_foreground_editor_and_allows_its_concurrent_input() {
        assert!(ForegroundGuard::from_sample(sample(TARGET, 1, 1), Some(TARGET.pid)).is_err());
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
        assert!(matches!(result, Err(BackendError::Execution(_))));
        assert_eq!(count.get(), 1);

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
}
