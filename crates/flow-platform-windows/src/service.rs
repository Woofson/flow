//! The manager as a service of Windows, which starts it when the computer starts.

use std::{
    ffi::OsString,
    io,
    path::PathBuf,
    sync::{
        OnceLock,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use windows::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE,
};
use windows_service::{
    Error, define_windows_service,
    service::{
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceControl,
        ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceFailureActions,
        ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

use crate::quote::words;

const NAME: &str = "RemoteHost";
const TITLE: &str = "Remote Host";
const ABOUT: &str = "Lets your other computers use this one.";
/// Everything has to be put back before it stops.
const PATIENCE: Duration = Duration::from_secs(30);

/// What Windows tells the manager.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Stop,
    /// Somebody signed in or out, or another user is at the screen.
    Session,
}

/// Returns false if the host cannot go on. Windows does not start it again then.
type Work = fn(&Receiver<Event>) -> bool;

static WORK: OnceLock<Work> = OnceLock::new();

/// Runs until Windows stops the service. Fails if Windows did not start this program.
pub fn run(work: Work) -> io::Result<()> {
    let _ = WORK.set(work);
    service_dispatcher::start(NAME, service_entry).map_err(plain)
}

define_windows_service!(service_entry, service_main);

fn service_main(_: Vec<OsString>) {
    static HANDLE: OnceLock<ServiceStatusHandle> = OnceLock::new();
    let (send, events) = mpsc::channel();
    let handler = move |control| {
        match control {
            ServiceControl::Interrogate => {}
            ServiceControl::Stop | ServiceControl::Shutdown => {
                tell(HANDLE.get(), ServiceState::StopPending, 0);
                let _ = send.send(Event::Stop);
            }
            ServiceControl::SessionChange(_) => drop(send.send(Event::Session)),
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    };
    // Without it, Windows gives up on this service by itself.
    let Ok(handle) = service_control_handler::register(NAME, handler) else {
        return;
    };
    let handle = HANDLE.get_or_init(|| handle);
    tell(Some(handle), ServiceState::Running, 0);
    let fine = WORK.get().is_some_and(|work| work(&events));
    tell(Some(handle), ServiceState::Stopped, u32::from(!fine));
}

fn tell(handle: Option<&ServiceStatusHandle>, state: ServiceState, code: u32) {
    let accepted = match state {
        ServiceState::Running => {
            ServiceControlAccept::STOP
                | ServiceControlAccept::SHUTDOWN
                | ServiceControlAccept::SESSION_CHANGE
        }
        _ => ServiceControlAccept::empty(),
    };
    let status = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accepted,
        exit_code: match code {
            0 => ServiceExitCode::NO_ERROR,
            code => ServiceExitCode::ServiceSpecific(code),
        },
        checkpoint: 0,
        wait_hint: if state == ServiceState::StopPending {
            PATIENCE
        } else {
            Duration::ZERO
        },
        process_id: None,
    };
    if let Some(handle) = handle {
        // There is nobody to tell.
        let _ = handle.set_service_status(status);
    }
}

/// The options that the service starts with now, or `None` if there is no service.
pub fn options() -> io::Result<Option<Vec<OsString>>> {
    let Some(service) = open(ServiceAccess::QUERY_CONFIG)? else {
        return Ok(None);
    };
    // The whole line, although it is called a path.
    let line = service.query_config().map_err(plain)?.executable_path;
    Ok(Some(words(line.as_os_str())?.into_iter().skip(1).collect()))
}

/// Registers the service, or changes the one that is there. It starts with Windows.
pub fn register(program: PathBuf, options: Vec<OsString>) -> io::Result<()> {
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: TITLE.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: program,
        launch_arguments: options,
        dependencies: Vec::new(),
        // The system itself.
        account_name: None,
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START;
    let service = match open(access)? {
        Some(service) => {
            service.change_config(&info).map_err(plain)?;
            service
        }
        None => {
            let manager = manager(ServiceManagerAccess::CREATE_SERVICE)?;
            manager.create_service(&info, access).map_err(plain)?
        }
    };
    service.set_description(ABOUT).map_err(plain)?;
    let again = |seconds| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(seconds),
    };
    // Only after a crash: when it stops by itself, there is a reason.
    let actions = ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![again(1), again(10), again(60)]),
    };
    service.update_failure_actions(actions).map_err(plain)
}

/// Starts it and waits until it runs. Returns false if it ran already.
pub fn start() -> io::Result<bool> {
    let service = there(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?;
    match service.start::<OsString>(&[]) {
        Err(e) if is(&e, ERROR_SERVICE_ALREADY_RUNNING.0) => return Ok(false),
        result => result.map_err(plain)?,
    }
    wait(&service, ServiceState::Running)?;
    Ok(true)
}

/// Stops it, if there is one, and waits until everything is put back. Returns whether it ran.
pub fn stop() -> io::Result<bool> {
    let Some(service) = open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)? else {
        return Ok(false);
    };
    match service.stop() {
        Err(e) if is(&e, ERROR_SERVICE_NOT_ACTIVE.0) => return Ok(false),
        result => result.map_err(plain)?,
    };
    wait(&service, ServiceState::Stopped)?;
    Ok(true)
}

/// Returns false if there was none.
pub fn remove() -> io::Result<bool> {
    let Some(service) = open(ServiceAccess::DELETE)? else {
        return Ok(false);
    };
    service.delete().map_err(plain)?;
    Ok(true)
}

fn wait(service: &Service, wanted: ServiceState) -> io::Result<()> {
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        if service.query_status().map_err(plain)?.current_state == wanted {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(io::Error::other("the service did not answer in time"))
}

fn manager(access: ServiceManagerAccess) -> io::Result<ServiceManager> {
    let access = access | ServiceManagerAccess::CONNECT;
    ServiceManager::local_computer(None::<&str>, access).map_err(plain)
}

/// `None` if there is no such service.
fn open(access: ServiceAccess) -> io::Result<Option<Service>> {
    match manager(ServiceManagerAccess::CONNECT)?.open_service(NAME, access) {
        Ok(service) => Ok(Some(service)),
        Err(e) if is(&e, ERROR_SERVICE_DOES_NOT_EXIST.0) => Ok(None),
        Err(e) => Err(plain(e)),
    }
}

fn there(access: ServiceAccess) -> io::Result<Service> {
    open(access)?.ok_or_else(|| io::Error::other("Remote Host is not installed"))
}

fn is(error: &Error, code: u32) -> bool {
    matches!(error, Error::Winapi(e) if e.raw_os_error() == Some(code as i32))
}

fn plain(error: Error) -> io::Error {
    match error {
        Error::Winapi(e) => e,
        other => io::Error::other(other),
    }
}
