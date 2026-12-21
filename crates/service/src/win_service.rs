//! Windows Service Control Manager (SCM) hosting, installation, and removal.

use std::ffi::OsString;
use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use windows_service::define_windows_service;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl,
    ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
    ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo,
    ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult,
};
use windows_service::service_dispatcher;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use crate::runtime::{self, DEFAULT_LOG_DIR, RuntimeConfig};

/// Registered Windows service name.
pub const SERVICE_NAME: &str = "NetMonitor";
const SERVICE_DISPLAY_NAME: &str = "NetMonitor Bandwidth Service";
const SERVICE_DESCRIPTION: &str =
    "Monitors per-application network speeds and enforces bandwidth limits.";

define_windows_service!(ffi_service_main, service_main);

/// Entry point invoked when launched by the Windows Service Control Manager.
pub fn run_as_service() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("failed to start Windows service dispatcher")
}

/// Registers, configures recovery for, and starts the NetMonitor service.
pub fn install_service() -> Result<()> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .context("failed to open Windows Service Control Manager")?;

    let exe_path = std::env::current_exe()
        .context("failed to determine current executable path")?;

    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(SERVICE_DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe_path,
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };

    let service = match manager.create_service(
        &info,
        ServiceAccess::CHANGE_CONFIG
            | ServiceAccess::START
            | ServiceAccess::QUERY_STATUS,
    ) {
        Ok(svc) => svc,
        Err(_) => {
            let svc = manager
                .open_service(
                    SERVICE_NAME,
                    ServiceAccess::CHANGE_CONFIG
                        | ServiceAccess::START
                        | ServiceAccess::QUERY_STATUS,
                )
                .context(
                    "failed to create or open existing NetMonitor service",
                )?;
            svc.change_config(&info)
                .context("failed to update existing service configuration")?;
            svc
        }
    };

    let _ = service.set_description(SERVICE_DESCRIPTION);
    let _ = service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(
            86_400,
        )),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(5),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(15),
            },
            ServiceAction {
                action_type: ServiceActionType::Restart,
                delay: Duration::from_secs(60),
            },
        ]),
    });

    let status = service
        .query_status()
        .context("failed to query service status")?;
    if status.current_state != ServiceState::Running {
        service
            .start(&[] as &[&str])
            .context("failed to start NetMonitor service")?;
    }
    println!("NetMonitor service installed and started.");
    Ok(())
}

/// Stops (if running) and deletes the NetMonitor Windows service.
pub fn uninstall_service() -> Result<()> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT,
    )
    .context("failed to open Windows Service Control Manager")?;

    let service = manager
        .open_service(
            SERVICE_NAME,
            ServiceAccess::STOP
                | ServiceAccess::QUERY_STATUS
                | ServiceAccess::DELETE,
        )
        .context("failed to open NetMonitor service for removal")?;

    let status = service
        .query_status()
        .context("failed to query NetMonitor service status")?;
    if status.current_state != ServiceState::Stopped {
        let _ = service.stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(st) = service.query_status()
                && st.current_state == ServiceState::Stopped
            {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    service
        .delete()
        .context("failed to mark NetMonitor service for deletion")?;
    println!("NetMonitor service stopped and uninstalled.");
    Ok(())
}

fn service_main(_args: Vec<OsString>) {
    let _log_guard = init_file_logging();
    if let Err(err) = run_service_inner() {
        error!(error = %err, "NetMonitor Windows service failed");
    }
}

fn run_service_inner() -> Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let event_handler = move |control_event| match control_event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = shutdown_tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };

    let status_handle =
        service_control_handler::register(SERVICE_NAME, event_handler)
            .context("failed to register SCM control handler")?;

    set_status(&status_handle, ServiceState::StartPending, 0)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build Tokio runtime")?;

    set_status(&status_handle, ServiceState::Running, 0)?;
    info!("NetMonitor Windows service running");

    let result =
        rt.block_on(runtime::run(RuntimeConfig::for_service(), shutdown_rx));

    let exit_code = if result.is_ok() { 0 } else { 1 };
    let _ = set_status(&status_handle, ServiceState::Stopped, exit_code);
    result
}

fn set_status(
    handle: &service_control_handler::ServiceStatusHandle,
    state: ServiceState,
    exit_code: u32,
) -> Result<()> {
    let controls = if state == ServiceState::Running {
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
    } else {
        ServiceControlAccept::empty()
    };
    handle
        .set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: controls,
            exit_code: ServiceExitCode::Win32(exit_code),
            checkpoint: 0,
            wait_hint: Duration::from_secs(5),
            process_id: None,
        })
        .context("failed to report Windows service status")
}

fn init_file_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    if fs::create_dir_all(DEFAULT_LOG_DIR).is_err() {
        return None;
    }
    let file_appender =
        tracing_appender::rolling::daily(DEFAULT_LOG_DIR, "netmonitor.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(non_blocking)
        .try_init();
    Some(guard)
}
