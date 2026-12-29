//! "Launch at Login" via `SMAppService.mainAppService`: macOS lists the bundle itself in
//! System Settings → General → Login Items. Works only when running from `Barkley.app`.

use objc2_service_management::{SMAppService, SMAppServiceStatus};

fn status() -> SMAppServiceStatus {
    unsafe { SMAppService::mainAppService().status() }
}

pub fn is_enabled() -> bool {
    status() == SMAppServiceStatus::Enabled
}

/// `Barkley --login-item status|on|off`, for the Config plugin: only the app's
/// own executable may ask about its login item. Prints whether it's on.
pub fn cli(what: &str) -> Result<(), String> {
    let on = matches!(status(), SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval);
    if (what == "on" && !on) || (what == "off" && on) {
        toggle()?;
    }
    println!("{}", if is_enabled() { "on" } else { "off" });
    Ok(())
}

/// Registers when off, unregisters when on (or still awaiting approval).
pub fn toggle() -> Result<(), String> {
    let service = unsafe { SMAppService::mainAppService() };
    let result = match unsafe { service.status() } {
        SMAppServiceStatus::Enabled | SMAppServiceStatus::RequiresApproval => unsafe {
            service.unregisterAndReturnError()
        },
        _ => unsafe { service.registerAndReturnError() },
    };
    result.map_err(|e| e.localizedDescription().to_string())?;
    // The user turned Barkley off in Login Items earlier; only they can turn it back on there.
    if unsafe { service.status() } == SMAppServiceStatus::RequiresApproval {
        unsafe { SMAppService::openSystemSettingsLoginItems() };
    }
    Ok(())
}
