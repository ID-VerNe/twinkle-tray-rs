//! Minimal COM/WMI fallback for laptop internal panels when `\\.\LCD` IOCTL is unavailable.
//!
//! Only invoked when an internal panel is detected and `\\.\LCD` fails, so desktop systems
//! pay zero overhead.

use std::ptr;

use tt_core::clamp_percent;
use windows::core::{w, BSTR, VARIANT};
use windows::Win32::Foundation::RPC_E_TOO_LATE;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CONNECT, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_CONNECT_USE_MAX_WAIT,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
};

struct ComScope {
    should_uninit: bool,
    usable: bool,
}

impl ComScope {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Self {
                should_uninit: true,
                usable: true,
            }
        } else if hr.0 == windows::Win32::Foundation::RPC_E_CHANGED_MODE.0 {
            Self {
                should_uninit: false,
                usable: true,
            }
        } else {
            Self {
                should_uninit: false,
                usable: false,
            }
        }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn connect_wmi() -> Option<IWbemServices> {
    let sec = unsafe {
        CoInitializeSecurity(
            None,
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_CONNECT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        )
    };
    if sec.is_err() && sec != Err(RPC_E_TOO_LATE.into()) {
        return None;
    }

    let locator: IWbemLocator = unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_ALL) }.ok()?;
    let ns = BSTR::from("ROOT\\WMI");
    unsafe {
        locator
            .ConnectServer(
                &ns,
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                WBEM_FLAG_CONNECT_USE_MAX_WAIT.0,
                &BSTR::new(),
                None,
            )
            .ok()
    }
}

/// Queries `WmiMonitorBrightness.CurrentBrightness` from `ROOT\WMI`.
pub fn query_wmi_brightness() -> Option<u8> {
    let com = ComScope::init();
    if !com.usable {
        return None;
    }
    let service = connect_wmi()?;
    let enumerator = unsafe {
        service
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT CurrentBrightness FROM WmiMonitorBrightness"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .ok()?
    };

    let mut objs = [None];
    let mut returned = 0u32;
    let hr = unsafe { enumerator.Next(500, &mut objs, &mut returned) };
    if hr.is_err() || returned == 0 {
        return None;
    }
    let obj = objs[0].as_ref()?;
    let mut val = VARIANT::default();
    unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut val, None, None) }.ok()?;
    let raw = i32::try_from(&val).ok()?;
    Some(clamp_percent(raw))
}

/// Invokes `WmiMonitorBrightnessMethods.WmiSetBrightness(0, brightness)` in `ROOT\WMI`.
pub fn set_wmi_brightness(brightness: u8) -> Result<(), String> {
    let com = ComScope::init();
    if !com.usable {
        return Err("COM initialization failed for WMI".to_string());
    }
    let service = connect_wmi().ok_or_else(|| "failed to connect to ROOT\\WMI".to_string())?;
    let clamped = clamp_percent(i32::from(brightness));

    let enumerator = unsafe {
        service
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from("SELECT * FROM WmiMonitorBrightnessMethods"),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .map_err(|e| format!("WMI ExecQuery failed: {e}"))?
    };

    let mut objs = [None];
    let mut returned = 0u32;
    let hr = unsafe { enumerator.Next(500, &mut objs, &mut returned) };
    if hr.is_err() || returned == 0 {
        return Err("no WmiMonitorBrightnessMethods instance found".to_string());
    }
    let obj = objs[0]
        .as_ref()
        .ok_or_else(|| "empty WMI method object".to_string())?;

    let mut class_obj: Option<IWbemClassObject> = None;
    unsafe {
        service
            .GetObject(
                &BSTR::from("WmiMonitorBrightnessMethods"),
                Default::default(),
                None,
                Some(&mut class_obj),
                None,
            )
            .map_err(|e| format!("WMI GetObject failed: {e}"))?;
    }
    let class_obj =
        class_obj.ok_or_else(|| "WmiMonitorBrightnessMethods class missing".to_string())?;

    let mut in_def: Option<IWbemClassObject> = None;
    unsafe {
        class_obj
            .GetMethod(w!("WmiSetBrightness"), 0, &mut in_def, ptr::null_mut())
            .map_err(|e| format!("WMI GetMethod failed: {e}"))?;
    }
    let in_def = in_def.ok_or_else(|| "WmiSetBrightness input definition missing".to_string())?;
    let in_params = unsafe {
        in_def
            .SpawnInstance(0)
            .map_err(|e| format!("WMI SpawnInstance failed: {e}"))?
    };

    let timeout = VARIANT::from(0u8);
    let _ = unsafe { in_params.Put(w!("Timeout"), 0, &timeout, 0) };

    let level = VARIANT::from(clamped);
    unsafe {
        in_params
            .Put(w!("Brightness"), 0, &level, 0)
            .map_err(|e| format!("WMI Put(Brightness) failed: {e}"))?;
    }

    let mut path_var = VARIANT::default();
    unsafe {
        obj.Get(w!("__PATH"), 0, &mut path_var, None, None)
            .map_err(|e| format!("WMI Get(__PATH) failed: {e}"))?;
    }
    let path_bstr =
        BSTR::try_from(&path_var).map_err(|_| "WMI __PATH is not a BSTR".to_string())?;

    unsafe {
        service
            .ExecMethod(
                &path_bstr,
                &BSTR::from("WmiSetBrightness"),
                Default::default(),
                None,
                &in_params,
                None,
                None,
            )
            .map_err(|e| format!("WMI ExecMethod(WmiSetBrightness) failed: {e}"))?;
    }

    Ok(())
}
