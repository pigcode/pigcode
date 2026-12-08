//! Transient visual event bus for Computer Use ghost cursors and overlay HUDs.
//!
//! Decouples headless CUA execution (host / MCP worker threads) from native UI overlay loops
//! with a bounded FIFO queue that prioritizes lifecycle events (`TurnEnded`, `SessionClosed`)
//! over high-frequency pointer motion events under backpressure.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

/// Maximum number of queued visual events before drop-oldest eviction kicks in.
pub const MAX_PENDING_VISUAL_EVENTS: usize = 256;

/// Normalizes a logical thread/session identifier for visual telemetry, falling back to
/// `"default"` when empty or whitespace-only.
#[must_use]
pub fn normalize_visual_thread_id(thread_id: &str) -> String {
    let trimmed = thread_id.trim();
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// Transient visual telemetry emitted during Computer Use execution.
#[derive(Debug, Clone, PartialEq)]
pub enum CuaVisualEvent {
    TargetBound {
        thread_id: String,
        pid: Option<u32>,
        window_id: Option<String>,
        app_name: String,
    },
    PointerMove {
        thread_id: String,
        x: f32,
        y: f32,
        action_title: Option<String>,
    },
    PointerClick {
        thread_id: String,
        x: f32,
        y: f32,
        double_click: bool,
        action_title: Option<String>,
    },
    PointerDrag {
        thread_id: String,
        from: (f32, f32),
        to: (f32, f32),
        action_title: Option<String>,
    },
    PointerScroll {
        thread_id: String,
        x: f32,
        y: f32,
        action_title: Option<String>,
    },
    KeyAction {
        thread_id: String,
        x: Option<f32>,
        y: Option<f32>,
        action_title: Option<String>,
    },
    TurnEnded {
        thread_id: String,
    },
    SessionClosed {
        thread_id: String,
    },
}

impl CuaVisualEvent {
    /// Returns the logical session/thread identifier associated with this event.
    #[must_use]
    pub fn thread_id(&self) -> &str {
        match self {
            Self::TargetBound { thread_id, .. }
            | Self::PointerMove { thread_id, .. }
            | Self::PointerClick { thread_id, .. }
            | Self::PointerDrag { thread_id, .. }
            | Self::PointerScroll { thread_id, .. }
            | Self::KeyAction { thread_id, .. }
            | Self::TurnEnded { thread_id }
            | Self::SessionClosed { thread_id } => thread_id,
        }
    }

    fn is_preserved(&self) -> bool {
        matches!(
            self,
            Self::TargetBound { .. } | Self::TurnEnded { .. } | Self::SessionClosed { .. }
        )
    }
}

/// Thread-safe bounded event bus bridging CUA producers to an overlay UI wake loop.
#[derive(Default)]
pub struct CuaVisualEventBus {
    queue: Mutex<VecDeque<CuaVisualEvent>>,
    wake: Mutex<Option<WakeCallback>>,
}

impl fmt::Debug for CuaVisualEventBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pending = self
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        let has_wake = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        f.debug_struct("CuaVisualEventBus")
            .field("pending", &pending)
            .field("has_wake", &has_wake)
            .finish()
    }
}

impl CuaVisualEventBus {
    /// Creates a new shared visual event bus.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Registers or replaces the wake callback invoked whenever an event is emitted.
    ///
    /// Any previously registered callback is dropped after releasing the internal mutex.
    pub fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let prev = {
            let mut guard = self.wake.lock().unwrap_or_else(PoisonError::into_inner);
            guard.replace(wake)
        };
        drop(prev);
    }

    /// Enqueues a visual event and wakes the registered UI consumer (if any).
    ///
    /// When the queue reaches [`MAX_PENDING_VISUAL_EVENTS`], the oldest motion event is evicted
    /// first so `TargetBound`, `TurnEnded`, and `SessionClosed` are never dropped ahead of motion
    /// events. Internal locks are always released before invoking the wake callback.
    pub fn emit(&self, event: CuaVisualEvent) {
        {
            let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.len() >= MAX_PENDING_VISUAL_EVENTS {
                if let Some(evict_idx) = queue.iter().position(|e| !e.is_preserved()) {
                    queue.remove(evict_idx);
                    queue.push_back(event);
                } else if event.is_preserved() {
                    queue.pop_front();
                    queue.push_back(event);
                }
                // If the queue is already full exclusively of preserved events and the incoming
                // event is a motion event, drop the incoming motion event.
            } else {
                queue.push_back(event);
            }
        }

        let wake = self
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(cb) = wake {
            cb();
        }
    }

    /// Drains all currently queued events in FIFO order.
    #[must_use]
    pub fn drain(&self) -> Vec<CuaVisualEvent> {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn thread_id_helper_covers_all_variants() {
        let events = [
            CuaVisualEvent::TargetBound {
                thread_id: "t-1".into(),
                pid: Some(42),
                window_id: Some("w-1".into()),
                app_name: "Safari".into(),
            },
            CuaVisualEvent::PointerMove {
                thread_id: "t-2".into(),
                x: 10.0,
                y: 20.0,
                action_title: Some("Move".into()),
            },
            CuaVisualEvent::PointerClick {
                thread_id: "t-3".into(),
                x: 10.0,
                y: 20.0,
                double_click: true,
                action_title: None,
            },
            CuaVisualEvent::PointerDrag {
                thread_id: "t-4".into(),
                from: (0.0, 0.0),
                to: (50.0, 50.0),
                action_title: None,
            },
            CuaVisualEvent::PointerScroll {
                thread_id: "t-5".into(),
                x: 10.0,
                y: 20.0,
                action_title: None,
            },
            CuaVisualEvent::KeyAction {
                thread_id: "t-6".into(),
                x: Some(1.0),
                y: Some(2.0),
                action_title: Some("Type".into()),
            },
            CuaVisualEvent::TurnEnded {
                thread_id: "t-7".into(),
            },
            CuaVisualEvent::SessionClosed {
                thread_id: "t-8".into(),
            },
        ];

        for (idx, ev) in events.iter().enumerate() {
            assert_eq!(ev.thread_id(), format!("t-{}", idx + 1));
        }
    }

    #[test]
    fn wake_callback_fires_after_queue_lock_is_released() {
        let bus = CuaVisualEventBus::new();
        let wakes = Arc::new(AtomicUsize::new(0));
        let drained_counts = Arc::new(AtomicUsize::new(0));

        let bus_clone = Arc::clone(&bus);
        let wakes_clone = Arc::clone(&wakes);
        let drained_clone = Arc::clone(&drained_counts);
        bus.set_wake(Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::SeqCst);
            // Calling drain() synchronously inside wake verifies queue lock was released first.
            let items = bus_clone.drain();
            drained_clone.fetch_add(items.len(), Ordering::SeqCst);
        }));

        bus.emit(CuaVisualEvent::PointerMove {
            thread_id: "s-1".into(),
            x: 12.0,
            y: 34.0,
            action_title: None,
        });
        bus.emit(CuaVisualEvent::TurnEnded {
            thread_id: "s-1".into(),
        });

        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert_eq!(drained_counts.load(Ordering::SeqCst), 2);
        assert!(bus.drain().is_empty());
    }

    #[test]
    fn overflow_preserves_target_bound_turn_ended_and_session_closed_ahead_of_motion_events() {
        let bus = CuaVisualEventBus::new();

        // Emit binding and lifecycle events early, then flood with > MAX_PENDING_VISUAL_EVENTS motion events.
        bus.emit(CuaVisualEvent::TargetBound {
            thread_id: "bind-early".into(),
            pid: Some(777),
            window_id: Some("win-1".into()),
            app_name: "Finder".into(),
        });
        bus.emit(CuaVisualEvent::TurnEnded {
            thread_id: "turn-early".into(),
        });
        bus.emit(CuaVisualEvent::SessionClosed {
            thread_id: "closed-early".into(),
        });

        for i in 0..(MAX_PENDING_VISUAL_EVENTS + 120) {
            bus.emit(CuaVisualEvent::PointerMove {
                thread_id: "flood".into(),
                x: i as f32,
                y: 0.0,
                action_title: None,
            });
        }

        let drained = bus.drain();
        assert_eq!(drained.len(), MAX_PENDING_VISUAL_EVENTS);
        assert_eq!(
            drained[0],
            CuaVisualEvent::TargetBound {
                thread_id: "bind-early".into(),
                pid: Some(777),
                window_id: Some("win-1".into()),
                app_name: "Finder".into(),
            }
        );
        assert_eq!(
            drained[1],
            CuaVisualEvent::TurnEnded {
                thread_id: "turn-early".into()
            }
        );
        assert_eq!(
            drained[2],
            CuaVisualEvent::SessionClosed {
                thread_id: "closed-early".into()
            }
        );
        // The oldest motion events were evicted while the latest motion event survived.
        assert_eq!(
            drained.last(),
            Some(&CuaVisualEvent::PointerMove {
                thread_id: "flood".into(),
                x: (MAX_PENDING_VISUAL_EVENTS + 119) as f32,
                y: 0.0,
                action_title: None,
            })
        );
    }

    #[test]
    fn lifecycle_event_arriving_after_full_motion_queue_evicts_oldest_motion() {
        let bus = CuaVisualEventBus::new();

        for i in 0..MAX_PENDING_VISUAL_EVENTS {
            bus.emit(CuaVisualEvent::PointerMove {
                thread_id: "flood".into(),
                x: i as f32,
                y: 0.0,
                action_title: None,
            });
        }
        bus.emit(CuaVisualEvent::TurnEnded {
            thread_id: "flood".into(),
        });

        let drained = bus.drain();
        assert_eq!(drained.len(), MAX_PENDING_VISUAL_EVENTS);
        assert_eq!(
            drained[0],
            CuaVisualEvent::PointerMove {
                thread_id: "flood".into(),
                x: 1.0,
                y: 0.0,
                action_title: None,
            }
        );
        assert_eq!(
            drained.last(),
            Some(&CuaVisualEvent::TurnEnded {
                thread_id: "flood".into()
            })
        );
    }

    #[test]
    fn motion_event_does_not_evict_when_queue_is_all_lifecycle() {
        let bus = CuaVisualEventBus::new();

        for i in 0..MAX_PENDING_VISUAL_EVENTS {
            bus.emit(CuaVisualEvent::TurnEnded {
                thread_id: format!("t-{i}"),
            });
        }
        bus.emit(CuaVisualEvent::PointerMove {
            thread_id: "motion".into(),
            x: 1.0,
            y: 2.0,
            action_title: None,
        });

        let drained = bus.drain();
        assert_eq!(drained.len(), MAX_PENDING_VISUAL_EVENTS);
        assert!(
            drained
                .iter()
                .all(|ev| matches!(ev, CuaVisualEvent::TurnEnded { .. }))
        );
    }

    #[test]
    fn all_lifecycle_overflow_evicts_oldest_and_keeps_latest_fifo() {
        let bus = CuaVisualEventBus::new();

        for i in 0..MAX_PENDING_VISUAL_EVENTS {
            bus.emit(CuaVisualEvent::TurnEnded {
                thread_id: format!("t-{i}"),
            });
        }
        bus.emit(CuaVisualEvent::SessionClosed {
            thread_id: "newest".into(),
        });

        let drained = bus.drain();
        assert_eq!(drained.len(), MAX_PENDING_VISUAL_EVENTS);
        assert_eq!(
            drained[0],
            CuaVisualEvent::TurnEnded {
                thread_id: "t-1".into()
            }
        );
        assert_eq!(
            drained.last(),
            Some(&CuaVisualEvent::SessionClosed {
                thread_id: "newest".into()
            })
        );
    }
}
