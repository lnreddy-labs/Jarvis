//! Windows Service Control Manager (SCM) integration for `jarvisd`.
//! Compiled natively on Windows; provides a clear error on non-Windows hosts.

use anyhow::Result;
use std::future::Future;
use tokio::sync::watch;

#[cfg(windows)]
pub fn run_as_windows_service<F, Fut>(runner: F) -> Result<()>
where
    F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    use std::ffi::OsString;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::time::Duration;
    use windows_service::service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::{define_windows_service, service_dispatcher};

    type DaemonFuture = Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>;
    type ServiceRunner = Box<dyn FnOnce(watch::Receiver<bool>) -> DaemonFuture + Send + 'static>;

    static PENDING_RUNNER: Mutex<Option<ServiceRunner>> = Mutex::new(None);
    {
        let mut slot = PENDING_RUNNER
            .lock()
            .map_err(|_| anyhow::anyhow!("windows service runner lock poisoned"))?;
        *slot = Some(Box::new(move |shutdown_rx| Box::pin(runner(shutdown_rx))));
    }

    define_windows_service!(ffi_service_main, jarvis_service_main);

    fn jarvis_service_main(_arguments: Vec<OsString>) {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let status_handle = match service_control_handler::register(
            "JarvisDaemon",
            move |control_event| match control_event {
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    let _ = shutdown_tx.send(true);
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            },
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Running,
            controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });

        let maybe_runner = PENDING_RUNNER.lock().ok().and_then(|mut slot| slot.take());
        if let Some(runner) = maybe_runner {
            if let Ok(rt) = tokio::runtime::Runtime::new() {
                let _ = rt.block_on(runner(shutdown_rx));
            }
        }

        let _ = status_handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: ServiceState::Stopped,
            controls_accepted: ServiceControlAccept::empty(),
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        });
    }

    service_dispatcher::start("JarvisDaemon", ffi_service_main)?;
    Ok(())
}

#[cfg(not(windows))]
pub fn run_as_windows_service<F, Fut>(_runner: F) -> Result<()>
where
    F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
    Fut: Future<Output = Result<()>> + Send + 'static,
{
    anyhow::bail!("Windows Service mode is only supported on Windows; use `jarvisd run` instead.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[test]
    fn non_windows_service_returns_error_without_invoking_runner() {
        let invoked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&invoked);
        let res = run_as_windows_service(move |_shutdown_rx| async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        assert!(res.is_err());
        assert!(!invoked.load(std::sync::atomic::Ordering::SeqCst));
    }
}
