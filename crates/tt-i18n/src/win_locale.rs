//! Minimal zero-dependency Windows locale detection via `kernel32.dll`.

/// Detect the user's preferred Windows UI languages (in preference order),
/// falling back to `GetUserDefaultLocaleName` if needed.
pub fn detect_windows_languages() -> Vec<String> {
    #[cfg(windows)]
    {
        let mut langs = get_preferred_ui_languages();
        if let Some(default_locale) = get_user_default_locale_name() {
            if !langs
                .iter()
                .any(|l| l.eq_ignore_ascii_case(&default_locale))
            {
                langs.push(default_locale);
            }
        }
        langs
    }

    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Detect the primary Windows locale tag, falling back to `"en"`.
pub fn detect_windows_language() -> String {
    detect_windows_languages()
        .into_iter()
        .next()
        .unwrap_or_else(|| "en".to_string())
}

#[cfg(windows)]
const MUI_LANGUAGE_NAME: u32 = 0x8;
#[cfg(windows)]
const LOCALE_NAME_MAX_LENGTH: usize = 85;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetUserPreferredUILanguages(
        dw_flags: u32,
        pul_num_languages: *mut u32,
        pwsz_languages_buffer: *mut u16,
        pcch_languages_buffer: *mut u32,
    ) -> i32;

    fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
}

#[cfg(windows)]
fn get_preferred_ui_languages() -> Vec<String> {
    let mut num_langs: u32 = 0;
    let mut buf_len: u32 = 0;
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            std::ptr::null_mut(),
            &mut buf_len,
        )
    };
    if ok == 0 || buf_len == 0 {
        return Vec::new();
    }

    let mut buf = vec![0u16; buf_len as usize];
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut num_langs,
            buf.as_mut_ptr(),
            &mut buf_len,
        )
    };
    if ok == 0 {
        return Vec::new();
    }

    let mut result = Vec::new();
    for slice in buf.split(|&c| c == 0) {
        if slice.is_empty() {
            break;
        }
        let tag = String::from_utf16_lossy(slice);
        if !tag.is_empty() {
            result.push(tag);
        }
    }
    result
}

#[cfg(windows)]
fn get_user_default_locale_name() -> Option<String> {
    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 1 {
        return None;
    }
    let tag = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
    if tag.is_empty() {
        None
    } else {
        Some(tag)
    }
}
