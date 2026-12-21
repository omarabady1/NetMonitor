//! Windows process metadata lookup and liveness checks.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::slice;
use std::time::{Duration, Instant};

use engine::process::{ProcessInfo, ProcessResolver};
use parking_lot::Mutex;
use protocol::AppKey;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, FILETIME, HANDLE, STILL_ACTIVE,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
    TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{PCWSTR, PWSTR};

const CACHE_TTL: Duration = Duration::from_secs(1);

struct CachedProcess {
    creation_time: u64,
    checked_at: Instant,
    info: ProcessInfo,
}

/// Resolves Windows PIDs to executable paths and file descriptions.
#[derive(Default)]
pub struct WindowsProcessResolver {
    cache: Mutex<HashMap<u32, CachedProcess>>,
}

impl WindowsProcessResolver {
    /// Creates an empty [`WindowsProcessResolver`].
    pub fn new() -> Self {
        Self::default()
    }
}

impl ProcessResolver for WindowsProcessResolver {
    fn resolve(&self, pid: u32) -> ProcessInfo {
        if pid == 0 {
            return ProcessInfo::unknown();
        }
        if pid == 4 {
            return ProcessInfo::system();
        }
        if let Some(info) = self.resolve_via_handle(pid) {
            return info;
        }
        resolve_via_toolhelp(pid).unwrap_or_else(ProcessInfo::unknown)
    }
}

impl WindowsProcessResolver {
    fn resolve_via_handle(&self, pid: u32) -> Option<ProcessInfo> {
        let now = Instant::now();
        {
            let cache = self.cache.lock();
            if let Some(cached) = cache.get(&pid)
                && now.duration_since(cached.checked_at) < CACHE_TTL
            {
                return Some(cached.info.clone());
            }
        }

        let handle = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?
        };
        let creation_time = process_creation_time(handle);
        if let Some(ct) = creation_time {
            let mut cache = self.cache.lock();
            if let Some(cached) = cache.get_mut(&pid)
                && cached.creation_time == ct
            {
                cached.checked_at = now;
                let info = cached.info.clone();
                drop(cache);
                let _ = unsafe { CloseHandle(handle) };
                return Some(info);
            }
        }

        let exe_path = query_exe_path(handle);
        let _ = unsafe { CloseHandle(handle) };
        let exe_path = exe_path?;

        let display_name = file_description(&exe_path)
            .unwrap_or_else(|| fallback_stem(&exe_path));
        let info = ProcessInfo {
            app_key: AppKey::from_exe_path(&exe_path),
            exe_path: Some(exe_path),
            display_name,
        };
        if let Some(ct) = creation_time {
            self.cache.lock().insert(
                pid,
                CachedProcess {
                    creation_time: ct,
                    checked_at: now,
                    info: info.clone(),
                },
            );
        }
        Some(info)
    }
}

/// Returns `true` if the process with `pid` is currently running.
pub fn is_alive(pid: u32) -> bool {
    if pid == 0 || pid == 4 {
        return true;
    }
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
    {
        Ok(handle) => {
            let mut exit_code = 0u32;
            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            let _ = unsafe { CloseHandle(handle) };
            ok.is_ok() && exit_code == STILL_ACTIVE.0 as u32
        }
        Err(err) => err.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

fn process_creation_time(handle: HANDLE) -> Option<u64> {
    let mut created = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(
            handle,
            &mut created,
            &mut exit,
            &mut kernel,
            &mut user,
        )
        .ok()?;
    }
    Some(
        ((created.dwHighDateTime as u64) << 32)
            | (created.dwLowDateTime as u64),
    )
}

fn query_exe_path(handle: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn file_description(exe_path: &str) -> Option<String> {
    let wide_path = to_wide_null(exe_path);
    let size =
        unsafe { GetFileVersionInfoSizeW(PCWSTR(wide_path.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut block = vec![0u8; size as usize];
    unsafe {
        GetFileVersionInfoW(
            PCWSTR(wide_path.as_ptr()),
            None,
            size,
            block.as_mut_ptr().cast::<c_void>(),
        )
        .ok()?;
    }

    let (lang, codepage) =
        query_translation(&block).unwrap_or((0x0409, 0x04b0));
    let sub_block =
        format!("\\StringFileInfo\\{lang:04x}{codepage:04x}\\FileDescription");
    query_ver_string(&block, &sub_block)
}

fn query_translation(block: &[u8]) -> Option<(u16, u16)> {
    let query = to_wide_null("\\VarFileInfo\\Translation");
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let ok = unsafe {
        VerQueryValueW(
            block.as_ptr().cast::<c_void>(),
            PCWSTR(query.as_ptr()),
            &mut ptr,
            &mut len,
        )
    };
    if !ok.as_bool() || ptr.is_null() || (len as usize) < size_of::<[u16; 2]>()
    {
        return None;
    }
    // SAFETY: VerQueryValueW returned a valid pointer to at least 2 u16 values.
    let pair = unsafe { slice::from_raw_parts(ptr.cast::<u16>(), 2) };
    Some((pair[0], pair[1]))
}

fn query_ver_string(block: &[u8], sub_block: &str) -> Option<String> {
    let query = to_wide_null(sub_block);
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    let ok = unsafe {
        VerQueryValueW(
            block.as_ptr().cast::<c_void>(),
            PCWSTR(query.as_ptr()),
            &mut ptr,
            &mut len,
        )
    };
    if !ok.as_bool() || ptr.is_null() || len == 0 {
        return None;
    }
    // SAFETY: VerQueryValueW returns a pointer to `len` UTF-16 code units.
    let wide =
        unsafe { slice::from_raw_parts(ptr.cast::<u16>(), len as usize) };
    let trimmed = wide
        .iter()
        .position(|&c| c == 0)
        .map_or(wide, |i| &wide[..i]);
    let text = String::from_utf16_lossy(trimmed).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn resolve_via_toolhelp(pid: u32) -> Option<ProcessInfo> {
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()? };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    let mut found = None;
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            if entry.th32ProcessID == pid {
                let raw = &entry.szExeFile;
                let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                let name = String::from_utf16_lossy(&raw[..end]);
                found = Some(ProcessInfo {
                    app_key: AppKey::from_name(&name),
                    exe_path: None,
                    display_name: fallback_stem(&name),
                });
                break;
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snap) };
    found
}

fn fallback_stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .or_else(|| Path::new(path).file_name())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
