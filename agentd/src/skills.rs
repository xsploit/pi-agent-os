//! Skills that come with the system (agentd/skills/*.md: first line = when to use it).
//! They are ordinary library items: the human can edit, disable or delete them, and what the
//! human changed or deleted is never brought back or overwritten by an update.
use crate::broker::Broker;
use crate::store::now;
use rusqlite::params;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const BUILTIN: &[(&str, &str)] = &[
    ("shopping", include_str!("../skills/shopping.md")),
    ("buying-used", include_str!("../skills/buying-used.md")),
    ("parts-that-fit", include_str!("../skills/parts-that-fit.md")),
    ("deep-research", include_str!("../skills/deep-research.md")),
    ("watch-a-page", include_str!("../skills/watch-a-page.md")),
    ("trips-and-places", include_str!("../skills/trips-and-places.md")),
    ("documents-and-forms", include_str!("../skills/documents-and-forms.md")),
    ("reminders-and-tasks", include_str!("../skills/reminders-and-tasks.md")),
    ("music-finding", include_str!("../skills/music-finding.md")),
    ("new-connection", include_str!("../skills/new-connection.md")),
    ("coding-projects", include_str!("../skills/coding-projects.md")),
    ("bots-and-relays", include_str!("../skills/bots-and-relays.md")),
    ("pi-care", include_str!("../skills/pi-care.md")),
    ("inbox-and-replies", include_str!("../skills/inbox-and-replies.md")),
    ("calendar", include_str!("../skills/calendar.md")),
    ("messaging-people", include_str!("../skills/messaging-people.md")),
    ("groceries", include_str!("../skills/groceries.md")),
    ("notes-and-lists", include_str!("../skills/notes-and-lists.md")),
    ("translation", include_str!("../skills/translation.md")),
    ("restaurant-reservations", include_str!("../skills/restaurant-reservations.md")),
    ("home-devices", include_str!("../skills/home-devices.md")),
    ("forgetting", include_str!("../skills/forgetting.md")),
    ("meeting-follow-up", include_str!("../skills/meeting-follow-up.md")),
];

fn hash(t: &str) -> String { format!("{:x}", Sha256::digest(t)) }

impl Broker {
    /// Run at start. The setting remembers, per skill, its item and the text we last wrote.
    pub fn seed_skills(&self) {
        let mut known: Map<String, Value> = serde_json::from_str(&self.setting("builtin_skills")).unwrap_or_default();
        for (name, text) in BUILTIN {
            let text = text.replace('\r', "");
            let (about, body) = text.split_once('\n').unwrap_or((&text, ""));
            let (body, want) = (body.trim(), hash(&text));
            match known.get(*name).cloned() {
                None => {
                    let id = self.add_item("skill", name, body, &json!({"description": about, "builtin": true}), "enabled");
                    known.insert(name.to_string(), json!({"id": id, "text": want, "body": hash(body)}));
                }
                Some(k) if k["text"] != json!(want) => {
                    let Some(item) = self.item(k["id"].as_str().unwrap_or("")) else { continue };
                    if json!(hash(item["body"].as_str().unwrap_or(""))) != k["body"] { continue; }
                    self.store.exec("UPDATE items SET body=?, data=?, updated=? WHERE id=?", params![body, json!({"description": about, "builtin": true}).to_string(), now(), k["id"].as_str()]);
                    known.insert(name.to_string(), json!({"id": k["id"], "text": want, "body": hash(body)}));
                }
                _ => {}
            }
        }
        self.set_setting("builtin_skills", &Value::Object(known).to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{test_broker, Caller};

    #[tokio::test] async fn builtin_skills_respect_the_humans_changes() {
        let b = test_broker();
        let list = || { let b = b.clone(); async move { b.handle(&Caller::Human("pi".into()), "item.list", json!({"kind": "skill"})).await.unwrap().as_array().unwrap().clone() } };
        b.seed_skills();
        b.seed_skills();
        let all = list().await;
        assert_eq!(all.len(), BUILTIN.len());
        assert!(all.iter().all(|k| k["status"] == "enabled" && k["data"]["description"].as_str().unwrap().len() > 10));
        let id = |n: &str| all.iter().find(|k| k["title"] == n).unwrap()["id"].as_str().unwrap().to_string();
        // deleted stays deleted, edited stays edited, untouched ones are updated
        let pi = Caller::Human("pi".into());
        b.handle(&pi, "item.delete", json!({"id": id("shopping")})).await.unwrap();
        b.handle(&pi, "item.set", json!({"id": id("pi-care"), "body": "mine"})).await.unwrap();
        let mut known: Map<String, Value> = serde_json::from_str(&b.setting("builtin_skills")).unwrap();
        for k in known.values_mut() { k["text"] = json!("older"); }
        b.set_setting("builtin_skills", &Value::Object(known).to_string());
        b.store.exec("UPDATE items SET data='{}' WHERE id=?", params![id("music-finding")]);
        b.seed_skills();
        assert_eq!(list().await.len(), BUILTIN.len() - 1);
        assert_eq!(b.item(&id("pi-care")).unwrap()["body"], "mine");
        assert_eq!(b.item(&id("music-finding")).unwrap()["data"]["builtin"], true);
    }
}
