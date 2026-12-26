//! Windows Service Control Manager (SCM) integration for `jarvisd`.
//! Compiled natively on Windows; provides a clear error on non-Windows hosts
//! while keeping the SCM state-transition driver cross-platform and unit-tested.

use anyhow::Result;
use std::future::Future;
use std::sync::Arc;
use tokio::sync::{oneshot, watch};

/// Cross-platform representation of Windows SCM service lifecycle states.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmState {
    StartPending,
    Running,
    StopPending,
    Stopped { exit_code: u32 },
}

/// Sink for Windows SCM state transitions (backed by `ServiceStatusHandle` on Windows
/// and a recording reporter in unit tests).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub trait ScmReporter: Send + Sync {
    fn report(&self, state: ScmState);
}

/// Handles a `Stop` or `Shutdown` control signal from Windows SCM by reporting `StopPending`
/// before broadcasting daemon shutdown.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn handle_stop_control(reporter: &dyn ScmReporter, shutdown_tx: &watch::Sender<bool>) {
    reporter.report(ScmState::StopPending);
    let _ = shutdown_tx.send(true);
}

/// Drives the Windows Service lifecycle deterministically:
/// 1. Reports `StartPending` before starting `runner`.
/// 2. Transitions to `Running` ONLY after `runner` signals readiness (post-`TcpListener::bind`).
/// 3. Captures the runner `Result` and reports `Stopped { exit_code: 0 }` on `Ok(())`
///    or `Stopped { exit_code: 1 }` on `Err(_)`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub async fn drive_service_lifecycle<F, Fut>(
    reporter: Arc<dyn ScmReporter>,
    shutdown_rx: watch::Receiver<bool>,
    runner: F,
) -> Result<()>
where
    F: FnOnce(watch::Receiver<bool>, oneshot::Sender<()>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    reporter.report(ScmState::StartPending);
    let (ready_tx, mut ready_rx) = oneshot::channel::<()>();
    let mut runner_fut = std::pin::pin!(runner(shutdown_rx, ready_tx));

    let run_result = tokio::select! {
        res = &mut runner_fut => res,
        ready = &mut ready_rx => {
            if ready.is_ok() {
                reporter.report(ScmState::Running);
            }
            runner_fut.await
        }
    };

    let exit_code = match &run_result {
        Ok(()) => 0,
        Err(err) => {
            tracing::error!(error = %err, "jarvisd Windows service runner exited with error");
            1
        }
    };
    reporter.report(ScmState::Stopped { exit_code });
    run_result
}

#[cfg(windows)]
pub fn run_as_windows_service<F, Fut>(runner: F) -> Result<()>
where
    F: FnOnce(watch::Receiver<bool>, oneshot::Sender<()>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    use std::ffi::OsString;
    use std::pin::Pin;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{
        self, ServiceControlHandlerResult, ServiceStatusHandle,
    };
    use windows_service::{define_windows_service, service_dispatcher};

    type DaemonFuture = Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>;
    type ServiceRunner =
        Box<dyn FnOnce(watch::Receiver<bool>, oneshot::Sender<()>) -> DaemonFuture + Send + 'static>;

    struct WindowsScmReporter {
        handle: Mutex<ServiceStatusHandle>,
    }

    impl ScmReporter for WindowsScmReporter {
        fn report(&self, state: ScmState) {
            let status = match state {
                ScmState::StartPending => ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::StartPending,
                    controls_accepted: ServiceControlAccept::empty(),
                    exit_code: ServiceExitCode::Win32(0),
                    checkpoint: 1,
                    wait_hint: Duration::from_secs(30),
                    process_id: None,
                },
                ScmState::Running => ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::Running,
                    controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
                    exit_code: ServiceExitCode::Win32(0),
                    checkpoint: 0,
                    wait_hint: Duration::default(),
                    process_id: None,
                },
                ScmState::StopPending => ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::StopPending,
                    controls_accepted: ServiceControlAccept::empty(),
                    exit_code: ServiceExitCode::Win32(0),
                    checkpoint: 1,
                    wait_hint: Duration::from_secs(15),
                    process_id: None,
                },
                ScmState::Stopped { exit_code } => ServiceStatus {
                    service_type: ServiceType::OWN_PROCESS,
                    current_state: ServiceState::Stopped,
                    controls_accepted: ServiceControlAccept::empty(),
                    exit_code: if exit_code == 0 {
                        ServiceExitCode::Win32(0)
                    } else {
                        ServiceExitCode::ServiceSpecific(exit_code)
                    },
                    checkpoint: 0,
                    wait_hint: Duration::default(),
                    process_id: None,
                },
            };
            if let Ok(guard) = self.handle.lock() {
                let _ = guard.set_service_status(status);
            }
        }
    }

    static PENDING_RUNNER: Mutex<Option<ServiceRunner>> = Mutex::new(None);
    {
        let mut slot = PENDING_RUNNER
            .lock()
            .map_err(|_| anyhow::anyhow!("windows service runner lock poisoned"))?;
        *slot = Some(Box::new(move |shutdown_rx, ready_tx| {
            Box::pin(runner(shutdown_rx, ready_tx))
        }));
    }

    define_windows_service!(ffi_service_main, jarvis_service_main);

    fn jarvis_service_main(_arguments: Vec<OsString>) {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let reporter_slot: Arc<OnceLock<Arc<dyn ScmReporter>>> = Arc::new(OnceLock::new());
        let handler_reporter = Arc::clone(&reporter_slot);

        let status_handle = match service_control_handler::register(
            "JarvisDaemon",
            move |control_event| match control_event {
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    if let Some(rep) = handler_reporter.get() {
                        handle_stop_control(rep.as_ref(), &shutdown_tx);
                    } else {
                        let _ = shutdown_tx.send(true);
                    }
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            },
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let reporter: Arc<dyn ScmReporter> = Arc::new(WindowsScmReporter {
            handle: Mutex::new(status_handle),
        });
        let _ = reporter_slot.set(Arc::clone(&reporter));

        let maybe_runner = PENDING_RUNNER.lock().ok().and_then(|mut slot| slot.take());
        let Some(runner) = maybe_runner else {
            reporter.report(ScmState::Stopped { exit_code: 1 });
            return;
        };

        match tokio::runtime::Runtime::new() {
            Ok(rt) => {
                let _ = rt.block_on(drive_service_lifecycle(reporter, shutdown_rx, runner));
            }
            Err(_) => {
                reporter.report(ScmState::Stopped { exit_code: 1 });
            }
        }
    }

    service_dispatcher::start("JarvisDaemon", ffi_service_main)?;
    Ok(())
}

#[cfg(not(windows))]
pub fn run_as_windows_service<F, Fut>(_runner: F) -> Result<()>
where
    F: FnOnce(watch::Receiver<bool>, oneshot::Sender<()>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    anyhow::bail!("Windows Service mode is only supported on Windows; use `jarvisd run` instead.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingReporter {
        states: Mutex<Vec<ScmState>>,
    }

    impl RecordingReporter {
        fn snapshot(&self) -> Vec<ScmState> {
            self.states
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        }
    }

    impl ScmReporter for RecordingReporter {
        fn report(&self, state: ScmState) {
            if let Ok(mut g) = self.states.lock() {
                g.push(state);
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_service_returns_error_without_invoking_runner() {
        let invoked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&invoked);
        let res = run_as_windows_service(move |_shutdown_rx, _ready_tx| async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        assert!(res.is_err());
        assert!(!invoked.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn scm_driver_reports_start_pending_then_nonzero_stopped_on_init_failure() {
        let reporter = Arc::new(RecordingReporter::default());
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);

        let res = drive_service_lifecycle(
            Arc::clone(&reporter) as Arc<dyn ScmReporter>,
            shutdown_rx,
            |_rx, _ready_tx| async move {
                anyhow::bail!("failed to bind listener")
            },
        )
        .await;

        assert!(res.is_err());
        assert_eq!(
            reporter.snapshot(),
            vec![ScmState::StartPending, ScmState::Stopped { exit_code: 1 }]
        );
    }

    #[tokio::test]
    async fn scm_driver_reports_start_pending_running_stop_pending_stopped_zero_on_clean_stop() {
        let reporter = Arc::new(RecordingReporter::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (started_tx, started_rx) = oneshot::channel::<()>();

        let reporter_for_driver = Arc::clone(&reporter) as Arc<dyn ScmReporter>;
        let driver_task = tokio::spawn(async move {
            drive_service_lifecycle(reporter_for_driver, shutdown_rx, |mut rx, ready_tx| async move {
                let _ = ready_tx.send(());
                let _ = started_tx.send(());
                let _ = rx.changed().await;
                Ok(())
            })
            .await
        });

        started_rx.await.expect("runner signaled readiness");
        // Allow driver select loop to record Running before Stop arrives
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        handle_stop_control(reporter.as_ref(), &shutdown_tx);

        let res = driver_task.await.expect("driver join");
        assert!(res.is_ok());
        assert_eq!(
            reporter.snapshot(),
            vec![
                ScmState::StartPending,
                ScmState::Running,
                ScmState::StopPending,
                ScmState::Stopped { exit_code: 0 },
            ]
        );
    }
}
