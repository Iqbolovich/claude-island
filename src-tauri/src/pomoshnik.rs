//! Текст сообщений от программы «Помощник» (локальная служба Telegram владельца).
//!
//! Уведомления Telegram Desktop часто без текста: превью скрыто в настройках
//! Telegram. «Помощник» получает те же сообщения и отдаёт последние, о которых
//! Telegram прислал бы уведомление (без чатов без звука), по адресу
//! `http://127.0.0.1:<port>/api/incoming` с ключом доступа. Где служба и ключ —
//! в `%APPDATA%\com.iqbolovich.pomoshnik\service.json`. Нет файла или служба не
//! отвечает — остров работает как раньше, только с уведомлениями Windows.

use serde::Deserialize;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Deserialize, Clone, Debug)]
pub struct Item {
    #[serde(default)]
    pub sender: String,
    #[serde(default)]
    pub chat_title: String,
    #[serde(default)]
    pub is_private: bool,
    #[serde(default)]
    pub text: String,
    /// время сообщения, секунды Unix
    #[serde(default)]
    pub unix: u64,
}

#[derive(Deserialize)]
struct Feed {
    boot: String,
    last_seq: u64,
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct ServiceInfo {
    port: u16,
    token_file: String,
}

/// Где искать службу: сначала Bridge (с декабря 2026 Telegram идёт через него), потом
/// прежний «Помощник». Раньше читался только «Помощник»: его файл остался на диске со
/// старым ключом, служба отвечала 401, и текст скрытых уведомлений не приходил.
const SERVICE_DIRS: &[&str] = &["com.iqbolovich.bridge", "com.iqbolovich.pomoshnik"];

fn service_in(dir: &std::path::Path) -> Option<(String, String)> {
    let info: ServiceInfo = serde_json::from_str(&std::fs::read_to_string(dir.join("service.json")).ok()?).ok()?;
    let token = std::fs::read_to_string(&info.token_file).ok()?.trim().to_string();
    if token.is_empty() {
        return None;
    }
    Some((format!("http://127.0.0.1:{}/api/incoming", info.port), token))
}

fn service_from(appdata: &std::path::Path) -> Option<(String, String)> {
    SERVICE_DIRS.iter().find_map(|d| service_in(&appdata.join(d)))
}

fn service() -> Option<(String, String)> {
    service_from(&PathBuf::from(std::env::var("APPDATA").ok()?))
}

/// Читатель ленты: помнит, что уже видел, и при перезапуске службы начинает заново.
#[derive(Default)]
pub struct Reader {
    boot: String,
    since: u64,
    ready: bool,
}

impl Reader {
    fn fetch(&self, since: u64) -> Option<Feed> {
        let (url, token) = service()?;
        ureq::get(&url)
            .query("since", &since.to_string())
            .query("limit", "20")
            .set("Authorization", &format!("Bearer {token}"))
            .timeout(Duration::from_secs(2))
            .call()
            .ok()?
            .into_json()
            .ok()
    }

    /// Есть ли куда обращаться (файл службы и ключ на месте).
    pub fn available(&self) -> bool {
        service().is_some()
    }

    /// Сообщения после прошлого вызова, от старых к новым. Перезапуск службы
    /// (сменился boot) — читаем её ленту с начала. Старое отсекает вызывающий —
    /// по времени уведомления.
    pub fn take_new(&mut self) -> Vec<Item> {
        let since = if self.ready { self.since } else { 0 };
        let Some(mut feed) = self.fetch(since) else { return vec![] };
        if self.ready && feed.boot != self.boot {
            match self.fetch(0) {
                Some(f) => feed = f,
                None => return vec![],
            }
        }
        self.boot = feed.boot.clone();
        self.ready = true;
        self.since = feed.last_seq;
        feed.items
    }
}

impl Item {
    /// «Кто» для острова: в группе — «Отправитель · Группа».
    pub fn from(&self) -> String {
        if self.is_private || self.chat_title.is_empty() || self.chat_title == self.sender {
            self.sender.clone()
        } else {
            format!("{} · {}", self.sender, self.chat_title)
        }
    }
}

/// Сообщение пришло только что: старое (от чата, о котором Telegram не уведомлял)
/// к свежему уведомлению не подставляем.
pub fn is_fresh(item: &Item) -> bool {
    item.unix + 90 >= now_unix()
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Подходит ли сообщение из ленты к уведомлению Telegram. Уведомление пришло в
/// `arrived` (секунды Unix): сообщение должно быть не старше чем за 20 с до него.
/// Если Telegram оставил в уведомлении имя (скрыт только текст) — имя должно совпасть.
pub fn matches(item: &Item, toast_from: &str, arrived: u64) -> bool {
    if item.unix + 20 < arrived {
        return false;
    }
    let from = norm(toast_from);
    if from.is_empty() || from == "telegram" || from == "telegramdesktop" {
        return true;
    }
    let (chat, sender) = (norm(&item.chat_title), norm(&item.sender));
    (!chat.is_empty() && (from.contains(&chat) || chat.contains(&from)))
        || (!sender.is_empty() && (from.contains(&sender) || sender.contains(&from)))
}

#[cfg(test)]
mod tests {
    use super::service_from;
    use std::path::Path;

    fn put(root: &Path, app: &str, port: u16, token: &str) {
        let dir = root.join(app);
        std::fs::create_dir_all(&dir).unwrap();
        let tf = dir.join("service.token");
        std::fs::write(&tf, token).unwrap();
        let info = serde_json::json!({ "port": port, "token_file": tf.to_string_lossy() });
        std::fs::write(dir.join("service.json"), info.to_string()).unwrap();
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("island-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn bridge_wins_over_old_assistant() {
        let root = temp("both");
        put(&root, "com.iqbolovich.pomoshnik", 1111, "old");
        put(&root, "com.iqbolovich.bridge", 2222, "new\r\n");
        let (url, token) = service_from(&root).unwrap();
        assert_eq!(url, "http://127.0.0.1:2222/api/incoming");
        assert_eq!(token, "new");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn old_assistant_still_works_alone() {
        let root = temp("old");
        put(&root, "com.iqbolovich.pomoshnik", 1111, "old");
        assert_eq!(service_from(&root).unwrap().1, "old");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nothing_installed() {
        assert!(service_from(&temp("none")).is_none());
    }
}
