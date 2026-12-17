//! Лимиты Claude: тот же запрос, которым пользуется страница claude.ai → Settings → Usage.

use crate::{secret, AppState};
use serde::Serialize;
use serde_json::Value;
use std::sync::mpsc::Receiver;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

const BASE: &str = "https://claude.ai/api";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Serialize, Clone, Default)]
pub struct Usage {
    pub ok: bool,
    pub pct: f64,
    pub week_pct: f64,
    /// ISO-время сброса, фронтенд разбирает его сам
    pub reset_at: String,
    pub week_reset_at: String,
    pub error: String,
    /// подробность ошибки для журнала (в окно не уходит)
    #[serde(skip)]
    pub detail: String,
    /// временная ошибка (сеть, непонятный ответ): опрос повторит раньше обычного,
    /// а остров до 5 минут показывает последние цифры вместо «нет связи»
    pub transient: bool,
}

const NET: &str = "Нет связи с claude.ai";
const ODD: &str = "Непонятный ответ claude.ai";

/// (текст для окна, подробность для журнала)
type Fault = (String, String);

fn fail(msg: &str) -> Usage {
    Usage { error: msg.into(), ..Default::default() }
}

fn fail_with(e: Fault) -> Usage {
    Usage { transient: e.0 == NET || e.0 == ODD, error: e.0, detail: e.1, ..Default::default() }
}

fn get(key: &str, url: &str) -> Result<Value, Fault> {
    let r = ureq::get(url)
        .set("Cookie", &format!("sessionKey={key}"))
        .set("User-Agent", UA)
        .set("Accept", "application/json")
        .timeout(Duration::from_secs(15))
        .call();
    match r {
        Ok(resp) => {
            let ct = resp.content_type().to_string();
            resp.into_json().map_err(|e| (ODD.into(), format!("{ct}: {e}")))
        }
        Err(ureq::Error::Status(401, _)) => Err(("Ключ устарел — обнови его в настройках".into(), String::new())),
        Err(ureq::Error::Status(c, _)) => Err((format!("claude.ai отказал ({c})"), String::new())),
        Err(e) => Err((NET.into(), e.to_string())),
    }
}

fn parse(v: &Value) -> Option<Usage> {
    let five = v.get("five_hour")?;
    let s = |o: Option<&Value>, k: &str| o.and_then(|x| x.get(k)).and_then(|x| x.as_str()).unwrap_or("").to_string();
    let n = |o: Option<&Value>| o.and_then(|x| x.get("utilization")).and_then(|x| x.as_f64()).unwrap_or(0.0);
    let week = v.get("seven_day");
    Some(Usage {
        ok: true,
        pct: n(Some(five)),
        week_pct: n(week),
        reset_at: s(Some(five), "resets_at"),
        week_reset_at: s(week, "resets_at"),
        error: String::new(),
        ..Default::default()
    })
}

/// Организаций может быть несколько — берём первую, у которой есть лимиты подписки.
pub fn fetch(key: &str, org: &mut Option<String>) -> Usage {
    if let Some(id) = org.clone() {
        match get(key, &format!("{BASE}/organizations/{id}/usage")) {
            Ok(v) => {
                if let Some(u) = parse(&v) {
                    return u;
                }
            }
            Err(e) => return fail_with(e),
        }
        *org = None;
    }
    let orgs = match get(key, &format!("{BASE}/organizations")) {
        Ok(v) => v,
        Err(e) => return fail_with(e),
    };
    for o in orgs.as_array().into_iter().flatten() {
        let Some(id) = o.get("uuid").and_then(|x| x.as_str()) else { continue };
        if let Ok(v) = get(key, &format!("{BASE}/organizations/{id}/usage")) {
            if let Some(u) = parse(&v) {
                *org = Some(id.to_string());
                return u;
            }
        }
    }
    fail("В аккаунте не нашлось лимитов подписки")
}

/// Опрос в фоне. Сигнал в канал (новый ключ, «обновить сейчас») будит его раньше срока.
pub fn start(app: AppHandle, poke: Receiver<()>) {
    std::thread::spawn(move || {
        let mut org = None;
        let mut last_err = String::new();
        let mut fails = 0u32;
        loop {
            let st = app.state::<AppState>();
            let secs = st.settings.lock().unwrap().poll_secs.clamp(10, 900);
            let u = match secret::load(&st.config_dir) {
                Some(key) => fetch(&key, &mut org),
                None => fail("Вставь ключ сессии в настройках"),
            };
            if u.error != last_err {
                if !u.error.is_empty() {
                    if u.detail.is_empty() { crate::ilog!("лимиты: {}", u.error); }
                    else { crate::ilog!("лимиты: {} ({})", u.error, u.detail); }
                }
                last_err = u.error.clone();
            }
            let _ = app.emit("usage-update", &u);
            // Временная ошибка — повторяем через 15, 30, 60 с, а не ждём весь обычный период:
            // одна потерянная попытка не должна оставлять остров без цифр на минуту и больше.
            fails = if u.transient { fails + 1 } else { 0 };
            let wait = if fails > 0 { retry_secs(fails).min(secs) } else { secs };
            let _ = poke.recv_timeout(Duration::from_secs(wait));
            while poke.try_recv().is_ok() {}
        }
    });
}

/// Пауза перед повтором после n-й временной ошибки подряд: 15, 30, 60, 60… с.
fn retry_secs(n: u32) -> u64 {
    15u64 << n.saturating_sub(1).min(2)
}

#[cfg(test)]
mod tests {
    use super::retry_secs;

    #[test]
    fn retries_back_off_to_a_minute() {
        assert_eq!([1, 2, 3, 4, 10].map(retry_secs), [15, 30, 60, 60, 60]);
    }
}
