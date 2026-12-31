//! Minimal COM/WMI fallback for laptop internal panels when `\\.\LCD` IOCTL is unavailable.
//!
//! Only invoked when an internal panel is detected and `\\.\LCD` fails, so desktop systems
//! pay zero overhead.

use tt_core::clamp_percent;

/// Transport abstraction for WMI brightness operations so caching and retry logic
/// can be unit-tested without Windows COM/WMI hardware.
pub trait WmiTransport {
    type Conn;
    type MethodDef;
    type InstancePath;

    fn connect(&mut self) -> Result<Self::Conn, String>;
    fn query_brightness(&mut self, conn: &Self::Conn) -> Result<Option<u8>, String>;
    fn fetch_method_def(&mut self, conn: &Self::Conn) -> Result<Self::MethodDef, String>;
    fn fetch_instance_path(&mut self, conn: &Self::Conn) -> Result<Self::InstancePath, String>;
    fn exec_set_brightness(
        &mut self,
        conn: &Self::Conn,
        method_def: &Self::MethodDef,
        instance_path: &Self::InstancePath,
        brightness: u8,
    ) -> Result<(), String>;
}

/// Persistent WMI brightness session caching the connection, `WmiSetBrightness`
/// input method definition, and instance `__PATH` across calls.
///
/// Field declaration order is load-bearing: `instance_path`, `method_def`, and `conn`
/// are declared before `transport` so all COM proxies are dropped before `ComScope`
/// invokes `CoUninitialize`.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct WmiSession<T: WmiTransport> {
    instance_path: Option<T::InstancePath>,
    method_def: Option<T::MethodDef>,
    conn: Option<T::Conn>,
    transport: T,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<T: WmiTransport> WmiSession<T> {
    pub fn new(transport: T) -> Self {
        Self {
            instance_path: None,
            method_def: None,
            conn: None,
            transport,
        }
    }

    /// Invalidates the cached WMI instance `__PATH` (called on display re-enumeration).
    pub fn invalidate_instance_path(&mut self) {
        self.instance_path = None;
    }

    fn clear_cached(&mut self) {
        self.instance_path = None;
        self.method_def = None;
        self.conn = None;
    }

    fn ensure_connected(&mut self) -> Result<(), String> {
        if self.conn.is_none() {
            self.conn = Some(self.transport.connect()?);
        }
        Ok(())
    }

    fn query_once(&mut self) -> Result<Option<u8>, String> {
        self.ensure_connected()?;
        let conn = self.conn.as_ref().expect("connected");
        self.transport.query_brightness(conn)
    }

    /// Queries `WmiMonitorBrightness.CurrentBrightness`, reconnecting once on COM/WMI error.
    pub fn query_brightness(&mut self) -> Option<u8> {
        match self.query_once() {
            Ok(val) => val,
            Err(_) => {
                self.clear_cached();
                match self.query_once() {
                    Ok(val) => val,
                    Err(_) => {
                        self.clear_cached();
                        None
                    }
                }
            }
        }
    }

    fn set_once(&mut self, clamped: u8) -> Result<(), String> {
        self.ensure_connected()?;
        let conn = self.conn.as_ref().expect("connected");
        if self.method_def.is_none() {
            self.method_def = Some(self.transport.fetch_method_def(conn)?);
        }
        if self.instance_path.is_none() {
            self.instance_path = Some(self.transport.fetch_instance_path(conn)?);
        }
        let method_def = self.method_def.as_ref().expect("cached method_def");
        let instance_path = self.instance_path.as_ref().expect("cached instance_path");
        self.transport
            .exec_set_brightness(conn, method_def, instance_path, clamped)
    }

    /// Invokes `WmiMonitorBrightnessMethods.WmiSetBrightness(0, brightness)`,
    /// reusing cached handles and reconnecting once on COM/WMI error.
    pub fn set_brightness(&mut self, brightness: u8) -> Result<(), String> {
        let clamped = clamp_percent(i32::from(brightness));
        match self.set_once(clamped) {
            Ok(()) => Ok(()),
            Err(_) => {
                self.clear_cached();
                let retry = self.set_once(clamped);
                if retry.is_err() {
                    self.clear_cached();
                }
                retry
            }
        }
    }
}

#[cfg(windows)]
mod win_com {
    use std::ptr;
    use std::thread::{self, ThreadId};

    use tt_core::clamp_percent;
    use windows::core::{w, BSTR, VARIANT};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, RPC_E_TOO_LATE};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_CONNECT, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    use windows::Win32::System::Wmi::{
        IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator, WBEM_FLAG_CONNECT_USE_MAX_WAIT,
        WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY,
    };

    use super::{WmiSession, WmiTransport};

    struct ComScope {
        owner_thread: ThreadId,
        should_uninit: bool,
        usable: bool,
    }

    impl ComScope {
        fn init() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let owner_thread = thread::current().id();
            if hr.is_ok() {
                Self {
                    owner_thread,
                    should_uninit: true,
                    usable: true,
                }
            } else if hr.0 == RPC_E_CHANGED_MODE.0 {
                Self {
                    owner_thread,
                    should_uninit: false,
                    usable: true,
                }
            } else {
                Self {
                    owner_thread,
                    should_uninit: false,
                    usable: false,
                }
            }
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.should_uninit && thread::current().id() == self.owner_thread {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    /// Windows COM/WMI transport backing `WmiBrightnessSession`.
    pub struct ComWmiTransport {
        com: ComScope,
    }

    impl ComWmiTransport {
        fn new() -> Self {
            Self {
                com: ComScope::init(),
            }
        }

        fn ensure_thread_com(&self) -> Result<Option<ComScope>, String> {
            if !self.com.usable {
                return Err("COM initialization failed for WMI".to_string());
            }
            if thread::current().id() == self.com.owner_thread {
                Ok(None)
            } else {
                let scope = ComScope::init();
                if !scope.usable {
                    return Err("COM initialization failed for WMI worker thread".to_string());
                }
                Ok(Some(scope))
            }
        }
    }

    impl WmiTransport for ComWmiTransport {
        type Conn = IWbemServices;
        type MethodDef = IWbemClassObject;
        type InstancePath = BSTR;

        fn connect(&mut self) -> Result<Self::Conn, String> {
            let _thread_com = self.ensure_thread_com()?;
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
                return Err(format!("WMI CoInitializeSecurity failed: {sec:?}"));
            }

            let locator: IWbemLocator = unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_ALL) }
                .map_err(|e| format!("WMI CoCreateInstance failed: {e}"))?;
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
                    .map_err(|e| format!("failed to connect to ROOT\\WMI: {e}"))
            }
        }

        fn query_brightness(&mut self, service: &Self::Conn) -> Result<Option<u8>, String> {
            let _thread_com = self.ensure_thread_com()?;
            let enumerator = unsafe {
                service
                    .ExecQuery(
                        &BSTR::from("WQL"),
                        &BSTR::from("SELECT CurrentBrightness FROM WmiMonitorBrightness"),
                        WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                        None,
                    )
                    .map_err(|e| format!("WMI ExecQuery(WmiMonitorBrightness) failed: {e}"))?
            };

            let mut objs = [None];
            let mut returned = 0u32;
            let hr = unsafe { enumerator.Next(500, &mut objs, &mut returned) };
            if hr.is_err() {
                return Err(format!("WMI Next(WmiMonitorBrightness) failed: {hr:?}"));
            }
            if returned == 0 {
                return Ok(None);
            }
            let Some(obj) = objs[0].as_ref() else {
                return Ok(None);
            };
            let mut val = VARIANT::default();
            unsafe {
                obj.Get(w!("CurrentBrightness"), 0, &mut val, None, None)
                    .map_err(|e| format!("WMI Get(CurrentBrightness) failed: {e}"))?;
            }
            let raw = i32::try_from(&val)
                .map_err(|_| "WMI CurrentBrightness is not an integer".to_string())?;
            Ok(Some(clamp_percent(raw)))
        }

        fn fetch_method_def(&mut self, service: &Self::Conn) -> Result<Self::MethodDef, String> {
            let _thread_com = self.ensure_thread_com()?;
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
            in_def.ok_or_else(|| "WmiSetBrightness input definition missing".to_string())
        }

        fn fetch_instance_path(
            &mut self,
            service: &Self::Conn,
        ) -> Result<Self::InstancePath, String> {
            let _thread_com = self.ensure_thread_com()?;
            let enumerator = unsafe {
                service
                    .ExecQuery(
                        &BSTR::from("WQL"),
                        &BSTR::from("SELECT __PATH FROM WmiMonitorBrightnessMethods"),
                        WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                        None,
                    )
                    .map_err(|e| format!("WMI ExecQuery(__PATH) failed: {e}"))?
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

            let mut path_var = VARIANT::default();
            unsafe {
                obj.Get(w!("__PATH"), 0, &mut path_var, None, None)
                    .map_err(|e| format!("WMI Get(__PATH) failed: {e}"))?;
            }
            BSTR::try_from(&path_var).map_err(|_| "WMI __PATH is not a BSTR".to_string())
        }

        fn exec_set_brightness(
            &mut self,
            service: &Self::Conn,
            in_def: &Self::MethodDef,
            path_bstr: &Self::InstancePath,
            clamped: u8,
        ) -> Result<(), String> {
            let _thread_com = self.ensure_thread_com()?;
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

            unsafe {
                service
                    .ExecMethod(
                        path_bstr,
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
    }

    /// Persistent Windows COM/WMI brightness session owned by `WindowsBackend`.
    pub struct WmiBrightnessSession {
        inner: WmiSession<ComWmiTransport>,
    }

    // SAFETY: `ComWmiTransport` initializes COM in `COINIT_MULTITHREADED` (MTA), ensures
    // any calling thread enters the MTA before touching proxies, guards `CoUninitialize`
    // to the owner thread, and `WindowsBackend` serializes all access behind a `Mutex`.
    unsafe impl Send for WmiBrightnessSession {}

    impl WmiBrightnessSession {
        pub fn new() -> Self {
            Self {
                inner: WmiSession::new(ComWmiTransport::new()),
            }
        }

        pub fn invalidate_instance_path(&mut self) {
            self.inner.invalidate_instance_path();
        }

        pub fn query_brightness(&mut self) -> Option<u8> {
            self.inner.query_brightness()
        }

        pub fn set_brightness(&mut self, brightness: u8) -> Result<(), String> {
            self.inner.set_brightness(brightness)
        }
    }
}

#[cfg(windows)]
pub use win_com::WmiBrightnessSession;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct MockWmiTransport {
        connect_calls: usize,
        query_calls: usize,
        method_def_calls: usize,
        instance_path_calls: usize,
        exec_calls: usize,
        brightness: u8,
        query_results: VecDeque<Result<Option<u8>, String>>,
        exec_results: VecDeque<Result<(), String>>,
        next_conn_id: usize,
    }

    impl WmiTransport for MockWmiTransport {
        type Conn = usize;
        type MethodDef = String;
        type InstancePath = String;

        fn connect(&mut self) -> Result<Self::Conn, String> {
            self.connect_calls += 1;
            self.next_conn_id += 1;
            Ok(self.next_conn_id)
        }

        fn query_brightness(&mut self, _conn: &Self::Conn) -> Result<Option<u8>, String> {
            self.query_calls += 1;
            if let Some(res) = self.query_results.pop_front() {
                return res;
            }
            Ok(Some(self.brightness))
        }

        fn fetch_method_def(&mut self, conn: &Self::Conn) -> Result<Self::MethodDef, String> {
            self.method_def_calls += 1;
            Ok(format!("WmiSetBrightness@{conn}"))
        }

        fn fetch_instance_path(&mut self, conn: &Self::Conn) -> Result<Self::InstancePath, String> {
            self.instance_path_calls += 1;
            Ok(format!("WmiMonitorBrightnessMethods.InstanceName='{conn}'"))
        }

        fn exec_set_brightness(
            &mut self,
            _conn: &Self::Conn,
            _method_def: &Self::MethodDef,
            _instance_path: &Self::InstancePath,
            brightness: u8,
        ) -> Result<(), String> {
            self.exec_calls += 1;
            if let Some(res) = self.exec_results.pop_front() {
                if res.is_ok() {
                    self.brightness = brightness;
                }
                return res;
            }
            self.brightness = brightness;
            Ok(())
        }
    }

    #[test]
    fn wmi_session_reuses_cached_connection_and_metadata_across_ticks() {
        let transport = MockWmiTransport {
            brightness: 45,
            ..Default::default()
        };
        let mut session = WmiSession::new(transport);

        assert_eq!(session.query_brightness(), Some(45));
        assert_eq!(session.transport.connect_calls, 1);

        // Multiple slider ticks reuse connection, method_def, and instance_path.
        for level in [50, 60, 70, 80, 120] {
            session.set_brightness(level).unwrap();
        }
        assert_eq!(session.transport.brightness, 100);
        assert_eq!(session.transport.connect_calls, 1);
        assert_eq!(session.transport.method_def_calls, 1);
        assert_eq!(session.transport.instance_path_calls, 1);
        assert_eq!(session.transport.exec_calls, 5);

        // Invalidating __PATH on re-enumeration refreshes only the instance path.
        session.invalidate_instance_path();
        session.set_brightness(35).unwrap();
        assert_eq!(session.transport.connect_calls, 1);
        assert_eq!(session.transport.method_def_calls, 1);
        assert_eq!(session.transport.instance_path_calls, 2);
        assert_eq!(session.transport.exec_calls, 6);
    }

    #[test]
    fn wmi_session_reconnects_once_on_transient_failure() {
        let mut transport = MockWmiTransport::default();
        transport
            .exec_results
            .push_back(Err("COM disconnected".into()));
        transport.exec_results.push_back(Ok(()));

        let mut session = WmiSession::new(transport);
        session.set_brightness(65).unwrap();

        assert_eq!(session.transport.connect_calls, 2);
        assert_eq!(session.transport.method_def_calls, 2);
        assert_eq!(session.transport.instance_path_calls, 2);
        assert_eq!(session.transport.exec_calls, 2);
        assert_eq!(session.transport.brightness, 65);
    }

    #[test]
    fn wmi_session_propagates_error_on_consecutive_failures() {
        let mut transport = MockWmiTransport::default();
        transport.exec_results.push_back(Err("first fail".into()));
        transport.exec_results.push_back(Err("second fail".into()));

        let mut session = WmiSession::new(transport);
        let err = session.set_brightness(40).unwrap_err();
        assert_eq!(err, "second fail");
        assert_eq!(session.transport.connect_calls, 2);
        assert_eq!(session.transport.exec_calls, 2);
        assert!(session.conn.is_none());
        assert!(session.method_def.is_none());
        assert!(session.instance_path.is_none());
    }

    #[test]
    fn wmi_session_query_retries_once_on_error() {
        let mut transport = MockWmiTransport::default();
        transport.query_results.push_back(Err("stale proxy".into()));
        transport.query_results.push_back(Ok(Some(72)));

        let mut session = WmiSession::new(transport);
        assert_eq!(session.query_brightness(), Some(72));
        assert_eq!(session.transport.connect_calls, 2);
        assert_eq!(session.transport.query_calls, 2);
    }
}
