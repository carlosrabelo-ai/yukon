//! System service integration for `yukon-host` (Win32 Service Control Manager on Windows).

use std::process::ExitCode;
use std::sync::Arc;

use tokio::sync::Notify;

use crate::config::HostConfig;

/// Default Windows Service name registered with the Service Control Manager.
pub const WINDOWS_SERVICE_NAME: &str = "YukonHost";

#[cfg(target_os = "windows")]
mod win_scm {
    use std::ffi::c_void;
    use std::process::ExitCode;
    use std::sync::{Arc, Mutex, OnceLock};

    use tokio::sync::Notify;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
    use windows::Win32::System::Services::{
        RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
        SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
        SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };

    use crate::config::HostConfig;

    use super::WINDOWS_SERVICE_NAME;

    type RunnerFn = fn(HostConfig, Arc<Notify>) -> ExitCode;

    struct ServiceSlot {
        config: HostConfig,
        runner: RunnerFn,
    }

    #[derive(Clone, Copy)]
    struct SendStatusHandle(SERVICE_STATUS_HANDLE);

    // SAFETY: `SERVICE_STATUS_HANDLE` is an opaque Win32 SCM handle valid for `SetServiceStatus`
    // calls from any thread in the service process (including the SCM control callback thread).
    unsafe impl Send for SendStatusHandle {}

    static SERVICE_SLOT: OnceLock<Mutex<Option<ServiceSlot>>> = OnceLock::new();
    static STATUS_HANDLE: OnceLock<Mutex<Option<SendStatusHandle>>> = OnceLock::new();
    static SHUTDOWN_NOTIFY: OnceLock<Mutex<Option<Arc<Notify>>>> = OnceLock::new();

    fn wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn report_status(
        handle: SERVICE_STATUS_HANDLE,
        state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE,
        controls: u32,
        exit_code: u32,
        wait_hint_ms: u32,
    ) {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: controls,
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint_ms,
        };
        // SAFETY: `handle` is the valid handle returned by `RegisterServiceCtrlHandlerExW`.
        unsafe {
            let _ = SetServiceStatus(handle, &status);
        }
    }

    unsafe extern "system" fn control_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                if let Some(lock) = STATUS_HANDLE.get() {
                    if let Ok(guard) = lock.lock() {
                        if let Some(handle) = *guard {
                            report_status(handle.0, SERVICE_STOP_PENDING, 0, NO_ERROR.0, 5_000);
                        }
                    }
                }
                if let Some(lock) = SHUTDOWN_NOTIFY.get() {
                    if let Ok(guard) = lock.lock() {
                        if let Some(notify) = guard.as_ref() {
                            notify.notify_waiters();
                        }
                    }
                }
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            _ => ERROR_CALL_NOT_IMPLEMENTED.0,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let name_wide = wide_null(WINDOWS_SERVICE_NAME);
        // SAFETY: `name_wide` is NUL-terminated UTF-16 and `control_handler` matches Win32 ABI.
        let handle = match unsafe {
            RegisterServiceCtrlHandlerExW(PCWSTR(name_wide.as_ptr()), Some(control_handler), None)
        } {
            Ok(h) => h,
            Err(_) => return,
        };

        let status_lock = STATUS_HANDLE.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = status_lock.lock() {
            *guard = Some(SendStatusHandle(handle));
        }

        report_status(handle, SERVICE_START_PENDING, 0, NO_ERROR.0, 3_000);

        let slot = SERVICE_SLOT
            .get()
            .and_then(|m| m.lock().ok())
            .and_then(|mut g| g.take());

        let Some(ServiceSlot { config, runner }) = slot else {
            report_status(handle, SERVICE_STOPPED, 0, 1, 0);
            return;
        };

        let shutdown_notify = Arc::new(Notify::new());
        let notify_lock = SHUTDOWN_NOTIFY.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = notify_lock.lock() {
            *guard = Some(Arc::clone(&shutdown_notify));
        }

        report_status(
            handle,
            SERVICE_RUNNING,
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
            NO_ERROR.0,
            0,
        );

        let exit_code = runner(config, shutdown_notify);
        let win32_exit = if exit_code == ExitCode::SUCCESS {
            NO_ERROR.0
        } else {
            1
        };
        report_status(handle, SERVICE_STOPPED, 0, win32_exit, 0);
    }

    pub fn dispatch(config: HostConfig, runner: RunnerFn) -> Result<ExitCode, String> {
        let slot_lock = SERVICE_SLOT.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = slot_lock.lock() {
            *guard = Some(ServiceSlot { config, runner });
        }

        let mut name_wide = wide_null(WINDOWS_SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name_wide.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];

        // SAFETY: `table` is properly null-terminated and `name_wide` outlives the call.
        unsafe {
            StartServiceCtrlDispatcherW(table.as_ptr()).map_err(|e| {
                format!(
                    "StartServiceCtrlDispatcherW failed (ensure YukonHost is started by Windows SCM): {e}"
                )
            })?;
        }
        Ok(ExitCode::SUCCESS)
    }
}

/// Runs `yukon-host` under the Windows Service Control Manager (`--service`).
pub fn run_windows_service(
    config: HostConfig,
    runner: fn(HostConfig, Arc<Notify>) -> ExitCode,
) -> Result<ExitCode, String> {
    #[cfg(target_os = "windows")]
    {
        win_scm::dispatch(config, runner)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (config, runner);
        Err(
            "--service is only supported on Windows; on Linux run under systemd with --managed"
                .to_owned(),
        )
    }
}
