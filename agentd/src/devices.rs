//! Paired phones: the web page from anywhere (Tailscale Funnel), without Tailscale on the phone.
//! The human makes a short one-time code on a device that already counts as them; the phone
//! types it once and gets its own long key, kept only as a hash here and revocable in Settings.
use crate::broker::Broker;
use crate::store::now;
use anyhow::{bail, Context};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// How long a pairing code works, and how many wrong tries end it.
const CODE_S: f64 = 600.0;
const TRIES: i64 = 10;
/// No look-alikes (0/O, 1/I/L): codes are read off one screen and typed on another.
const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

fn s<'a>(p: &'a Value, k: &str) -> &'a str { p[k].as_str().unwrap_or("") }
fn hash(x: &str) -> String { Sha256::digest(x.as_bytes()).iter().map(|b| format!("{b:02x}")).collect() }
fn random_code() -> String {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let c: String = bytes.iter().take(10).map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect();
    format!("{}-{}", &c[..5], &c[5..])
}
/// What a person typed: case, spaces and dashes do not matter.
fn normal(code: &str) -> String { code.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_uppercase() }

/// A QR code of the pairing address, as an SVG for the page.
fn qr_svg(text: &str) -> String {
    qrcode::QrCode::new(text.as_bytes()).map(|q| q.render::<qrcode::render::svg::Color>().min_dimensions(220, 220).quiet_zone(true).build()).unwrap_or_default()
}

impl Broker {
    fn devices(&self) -> Map<String, Value> { serde_json::from_str(&self.setting("devices")).unwrap_or_default() }

    /// The paired device a key belongs to (its name), if any.
    pub fn device_for(&self, key: &str) -> Option<String> {
        if key.len() < 40 { return None; }
        let h = hash(key);
        let mut all = self.devices();
        let (id, d) = all.iter().find(|(_, d)| s(d, "hash") == h).map(|(k, v)| (k.clone(), v.clone()))?;
        // when it was last used, written at most once a minute
        if d["last"].as_f64().unwrap_or(0.0) < now() - 60.0 {
            if let Some(x) = all.get_mut(&id) { x["last"] = json!(now()); }
            self.set_setting("devices", &Value::Object(all).to_string());
        }
        Some(s(&d, "name").to_string())
    }

    /// A phone typed (or scanned) a code: it gets its own key, once.
    pub fn pair_finish(&self, code: &str, name: &str) -> anyhow::Result<String> {
        let mut p: Value = serde_json::from_str(&self.setting("pair_code")).unwrap_or(Value::Null);
        if p.is_null() || p["until"].as_f64().unwrap_or(0.0) < now() { bail!("no pairing code is waiting; make a new one in Settings > Phones"); }
        if hash(&normal(code)) != s(&p, "hash") {
            let left = p["tries"].as_i64().unwrap_or(0) - 1;
            if left <= 0 { self.set_setting("pair_code", ""); bail!("too many wrong codes; make a new one in Settings > Phones"); }
            p["tries"] = json!(left);
            self.set_setting("pair_code", &p.to_string());
            bail!("that code is not right");
        }
        self.set_setting("pair_code", "");
        let mut all = self.devices();
        if all.len() >= 20 { bail!("20 devices at most; remove one in Settings > Phones"); }
        let key = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect::<String>().trim().to_string();
        let id = crate::store::new_id("device");
        all.insert(id, json!({"name": if name.is_empty() { "Phone".to_string() } else { name }, "hash": hash(&key), "created": now(), "last": now()}));
        self.set_setting("devices", &Value::Object(all).to_string());
        self.emit(json!({"event": "devices"}));
        Ok(key)
    }

    /// Human-only RPC (checked by the caller).
    pub fn handle_devices(&self, method: &str, p: &Value) -> anyhow::Result<Value> {
        Ok(match method {
            "device.pair_start" => {
                let code = random_code();
                self.set_setting("pair_code", &json!({"hash": hash(&normal(&code)), "until": now() + CODE_S, "tries": TRIES}).to_string());
                let origin = s(p, "origin").trim_end_matches('/');
                let url = if origin.starts_with("https://") { format!("{origin}/#pair={}", normal(&code)) } else { String::new() };
                json!({"code": code, "url": url, "qr": if url.is_empty() { String::new() } else { qr_svg(&url) }, "minutes": (CODE_S / 60.0) as i64})
            }
            "device.list" => json!(self.devices().iter().map(|(id, d)| json!({"id": id, "name": d["name"], "created": d["created"], "last": d["last"]})).collect::<Vec<_>>()),
            "device.remove" => {
                let mut all = self.devices();
                let gone = all.remove(s(p, "id")).context("no such device")?;
                self.set_setting("devices", &Value::Object(all).to_string());
                // a removed phone stops getting notifications too (a lost phone must not keep reading along)
                self.store.exec("DELETE FROM push_subs WHERE who=?", rusqlite::params![format!("human:device:{}", s(&gone, "name"))]);
                json!({"ok": true})
            }
            _ => bail!("unknown method {method}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::broker::{test_broker, Caller};
    use serde_json::json;
    fn pi() -> Caller { Caller::Human("pi".into()) }

    #[tokio::test] async fn a_phone_pairs_once_and_can_be_removed() {
        let b = test_broker();
        assert!(b.pair_finish("ABCDE-FGHJK", "x").is_err(), "no code waiting");
        assert!(b.handle(&Caller::Brain, "device.pair_start", json!({})).await.is_err(), "only the human makes codes");
        let start = b.handle(&pi(), "device.pair_start", json!({"origin": "https://pi.tail1.ts.net"})).await.unwrap();
        let code = start["code"].as_str().unwrap().to_string();
        assert_eq!(code.len(), 11);
        assert!(start["url"].as_str().unwrap().starts_with("https://pi.tail1.ts.net/#pair=") && start["qr"].as_str().unwrap().contains("<svg"));
        assert!(b.pair_finish("WRONG-CODE1", "x").is_err());
        // typed loosely: lower case, no dash
        let key = b.pair_finish(&code.to_lowercase().replace('-', " "), "Pixel").unwrap();
        assert_eq!(b.device_for(&key).as_deref(), Some("Pixel"));
        assert!(b.pair_finish(&code, "again").is_err(), "a code works once");
        assert!(b.device_for("nope").is_none() && b.device_for(&"0".repeat(64)).is_none());
        assert!(!b.setting("devices").contains(&key), "only the hash is kept");
        let list = b.handle(&pi(), "device.list", json!({})).await.unwrap();
        assert!(!list.to_string().contains("hash"));
        b.handle(&pi(), "device.remove", json!({"id": list[0]["id"]})).await.unwrap();
        assert!(b.device_for(&key).is_none(), "a removed phone is out");
    }

    #[tokio::test] async fn guessing_ends_the_code() {
        let b = test_broker();
        let code = b.handle(&pi(), "device.pair_start", json!({})).await.unwrap()["code"].as_str().unwrap().to_string();
        for _ in 0..super::TRIES { assert!(b.pair_finish("AAAAA-AAAAA", "x").is_err()); }
        assert!(b.pair_finish(&code, "x").is_err(), "after ten wrong tries even the right code is dead");
    }
}
