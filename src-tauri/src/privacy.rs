//! Можно ли показывать, от кого сообщение и что в нём.
//!
//! Нельзя, если заблокирован Windows (экран блокировки) или Telegram Desktop
//! закрыт код-паролем. Тогда остров пишет только «Новое сообщение».
//! Код-пароль виден по дереву UI Automation: у заблокированного Telegram в окне
//! один виджет `Window::PasscodeLockWidget` (поле «Код доступа»), у открытого —
//! список чатов, а заголовок окна — просто «Telegram (N)» (виден и у окна, свёрнутого в трей).
//! Не удалось понять — считаем заблокированным.

use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW, WTS_CURRENT_SERVER_HANDLE,
    WTS_CURRENT_SESSION,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};

const LOCK_WIDGET: &str = "PasscodeLockWidget";
const MAX_DEPTH: u32 = 4;
const CACHE_FOR: Duration = Duration::from_secs(3);
/// WTS_SESSIONSTATE_LOCK из wtsapi32.h
const SESSION_LOCKED: i32 = 0;

/// Экран Windows заблокирован (Win+L, сон с паролем).
pub fn windows_locked() -> bool {
    unsafe {
        let mut buf = windows::core::PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buf, &mut bytes).is_err()
            || buf.is_null()
        {
            return true; // не узнали — не показываем
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let locked = info.Level == 1 && info.Data.WTSInfoExLevel1.SessionFlags == SESSION_LOCKED;
        WTSFreeMemory(buf.0 as _);
        locked
    }
}

/// Окна процесса Telegram.exe (и скрытые: Telegram, свёрнутый в трей, прячет окно) с заголовками.
fn telegram_windows() -> Vec<(HWND, String, bool)> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let out = &mut *(lp.0 as *mut Vec<(HWND, String, bool)>);
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(h, &mut buf);
        if n <= 0 {
            return true.into();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let Ok(ph) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return true.into() };
        let mut path = [0u16; 512];
        let mut len = path.len() as u32;
        let ok = QueryFullProcessImageNameW(ph, PROCESS_NAME_WIN32, windows::core::PWSTR(path.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(ph);
        if ok && String::from_utf16_lossy(&path[..len as usize]).to_lowercase().ends_with("telegram.exe") {
            out.push((h, String::from_utf16_lossy(&buf[..n as usize]), IsWindowVisible(h).as_bool()));
        }
        true.into()
    }
    let mut res = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut res as *mut _ as isize));
    }
    res
}

/// Заголовок без невидимых знаков и числа непрочитанных: «‎Чат @ ‎Аккаунт (5)» → «Чат @ Аккаунт».
fn title_base(title: &str) -> String {
    let t: String = title.chars().filter(|c| !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}')).collect();
    let t = t.trim();
    match t.strip_suffix(')').and_then(|x| x.rsplit_once(" (")) {
        Some((head, num)) if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) => head.trim().to_string(),
        _ => t.to_string(),
    }
}

/// Главное окно Telegram, а не служебные (_q_titlebar, DDE Server Window, «Просмотр медиа»…):
/// у него в заголовке число непрочитанных, «@ аккаунт» или ровно «Telegram».
fn is_main(title: &str) -> bool {
    let t = title.trim_end();
    title_base(title) == "Telegram" || t.contains(" @ ") || (t.ends_with(')') && title_base(title) != t)
}

fn has_lock_widget(walker: &IUIAutomationTreeWalker, el: &IUIAutomationElement, depth: u32) -> bool {
    unsafe {
        if el.CurrentAutomationId().is_ok_and(|id| id.to_string().contains(LOCK_WIDGET)) {
            return true;
        }
        if depth >= MAX_DEPTH {
            return false;
        }
        let mut child = walker.GetFirstChildElement(el).ok();
        let mut seen = 0;
        while let Some(c) = child {
            if c.as_raw().is_null() || seen > 20 {
                break;
            }
            if has_lock_widget(walker, &c, depth + 1) {
                return true;
            }
            seen += 1;
            child = walker.GetNextSiblingElement(&c).ok();
        }
        false
    }
}

pub struct Privacy {
    ua: Option<IUIAutomation>,
    /// UIA-проверка дорогая — её результат держим 3 с; заголовок и экран Windows проверяем всегда.
    widget: Option<(Instant, bool)>,
}

impl Privacy {
    /// Создавать в потоке, где уже вызван CoInitializeEx.
    pub fn new() -> Self {
        let ua = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
        Privacy { ua, widget: None }
    }

    fn widget_on_screen(&mut self, visible: &[HWND]) -> bool {
        if let Some((at, v)) = self.widget {
            if at.elapsed() < CACHE_FOR {
                return v;
            }
        }
        // без UI Automation проверить нельзя — считаем заблокированным
        let found = match &self.ua {
            None => true,
            Some(ua) => match unsafe { ua.ControlViewWalker() } {
                Err(_) => true,
                Ok(walker) => visible.iter().any(|h| unsafe {
                    ua.ElementFromHandle(*h).map_or(true, |root| has_lock_widget(&walker, &root, 0))
                }),
            },
        };
        self.widget = Some((Instant::now(), found));
        found
    }

    /// Telegram Desktop закрыт код-паролем. Не запущен — не заблокирован (и уведомлений нет).
    /// Не удалось понять — считаем заблокированным.
    pub fn telegram_locked(&mut self) -> bool {
        let wins = telegram_windows();
        if wins.is_empty() {
            return false;
        }
        let main: Vec<_> = wins.iter().filter(|(_, t, _)| is_main(t)).collect();
        if main.is_empty() {
            return true;
        }
        // у заблокированного Telegram заголовок — просто «Telegram (N)», без чата и аккаунта
        if main.iter().any(|(_, t, _)| title_base(t) == "Telegram") {
            return true;
        }
        let visible: Vec<HWND> = main.iter().filter(|(_, _, v)| *v).map(|(h, _, _)| *h).collect();
        !visible.is_empty() && self.widget_on_screen(&visible)
    }

    /// Показывать ли имя и текст.
    pub fn content_allowed(&mut self) -> bool {
        !windows_locked() && !self.telegram_locked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(title_base("Telegram (207844)"), "Telegram");
        assert_eq!(title_base("\u{200e}work @ \u{200e}Ivan Petrov (12345)"), "work @ Ivan Petrov");
        assert!(is_main("Telegram (207844)"));
        assert!(is_main("\u{200e}Team @ \u{200e}Ivan (5)"));
        assert!(!is_main("_q_titlebar"));
        assert!(!is_main("Просмотр медиа"));
        assert!(!is_main("DDE Server Window"));
    }
}
