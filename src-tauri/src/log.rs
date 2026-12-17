//! Журнал ошибок: island.log в папке настроек. Нужен, чтобы разобраться,
//! если у кого-то что-то не работает. Больше 512 КБ — начинаем заново.

use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;

static PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn init(dir: &PathBuf) {
    let p = dir.join("island.log");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > 512 * 1024) {
        let _ = std::fs::rename(&p, dir.join("island.old.log"));
    }
    let _ = PATH.set(p);
    std::panic::set_hook(Box::new(|info| write(&format!("PANIC: {info}"))));
    write(&format!("— запуск v{}", env!("CARGO_PKG_VERSION")));
}

pub fn path() -> Option<PathBuf> { PATH.get().cloned() }

/// Для сторожа: у него нет окна и init не вызывается — пишем в обычный журнал.
pub fn write_to_default(msg: &str) {
    if PATH.get().is_none() {
        let dir = PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join("com.iqbolovich.claudeisland");
        let _ = PATH.set(dir.join("island.log"));
    }
    write(msg);
}

pub fn write(msg: &str) {
    let Some(p) = PATH.get() else { return };
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{}] {msg}\n", stamp(ts));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Время в UTC: «2026-12-17 04:34:38Z». Раньше вместо даты писался номер суток с 1970 года.
fn stamp(ts: u64) -> String {
    let (days, s) = (ts / 86400, ts % 86400);
    // дни с 1970-01-01 → год, месяц, день (алгоритм Говарда Хиннанта)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

#[macro_export]
macro_rules! ilog { ($($t:tt)*) => { $crate::log::write(&format!($($t)*)) } }

#[cfg(test)]
mod tests {
    use super::stamp;

    #[test]
    fn dates() {
        assert_eq!(stamp(0), "1970-01-01 00:00:00Z");
        assert_eq!(stamp(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(stamp(20_804 * 86_400 + 4 * 3600 + 34 * 60 + 38), "2026-12-17 04:34:38Z");
        assert_eq!(stamp(1_798_761_599), "2026-12-31 23:59:59Z");
    }
}
