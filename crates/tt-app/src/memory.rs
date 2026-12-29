use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryStats {
    pub working_set_mb: f32,
    pub private_mb: f32,
}

pub fn current_process_memory() -> MemoryStats {
    unsafe { query_handle(GetCurrentProcess()).unwrap_or_default() }
}

pub fn process_memory_by_pid(pid: u32) -> Option<MemoryStats> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        .ok()?;
        let stats = query_handle(handle);
        let _ = CloseHandle(handle);
        stats
    }
}

unsafe fn query_handle(handle: windows::Win32::Foundation::HANDLE) -> Option<MemoryStats> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = K32GetProcessMemoryInfo(
        handle,
        (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
        counters.cb,
    );
    if ok.as_bool() {
        const MB: f32 = 1024.0 * 1024.0;
        Some(MemoryStats {
            working_set_mb: counters.WorkingSetSize as f32 / MB,
            private_mb: counters.PrivateUsage as f32 / MB,
        })
    } else {
        None
    }
}
