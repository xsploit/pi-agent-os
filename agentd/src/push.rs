//! Phone notifications through Web Push: when a reply is ready, when the agent has something to
//! say on its own (a check found something, a reminder), and when an action waits for the human's OK.
//! The browser on the phone hands us an address at its push service (Google, Apple, Mozilla,
//! Microsoft) and a key; every message is encrypted to that key (RFC 8291) and signed with our own
//! key (VAPID, RFC 8292), so the push service carries it but cannot read it.
//! Only the human adds or removes phones; the agent cannot point a notification anywhere.
use crate::broker::Broker;
use crate::store::now;
use anyhow::{anyhow, bail, Context};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use ring::{aead, agreement, hkdf};
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Push services a subscription may point at: the ones browsers use, nothing else.
const HOSTS: &[&str] = &["fcm.googleapis.com", "android.googleapis.com", "updates.push.services.mozilla.com", "web.push.apple.com"];
const HOST_SUFFIXES: &[&str] = &[".notify.windows.com", ".push.apple.com"];
/// Who to contact about our pushes (required by some services); the project, never the owner.
const CONTACT: &str = "https://github.com/xsploit/tuse";
/// What can notify, each one switchable in Settings.
pub const KINDS: &[&str] = &["reply", "background", "approval", "preview"];
const MAX_PHONES: usize = 20;
/// Notifications the agent sends with its notify tool, per hour (its messages have their own daily limit).
const NOTIFY_PER_HOUR: usize = 6;
static NOTIFIED: std::sync::Mutex<Vec<f64>> = std::sync::Mutex::new(Vec::new());

struct Len(usize);
impl hkdf::KeyType for Len { fn len(&self) -> usize { self.0 } }

fn hkdf(salt: &[u8], ikm: &[u8], info: &[&[u8]], n: usize) -> Vec<u8> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(ikm);
    let mut out = vec![0; n];
    prk.expand(info, Len(n)).and_then(|o| o.fill(&mut out)).expect("hkdf output length is valid");
    out
}

/// RFC 8291 after the key agreement: one aes128gcm record (header, then the sealed text).
fn seal(ecdh: &[u8], as_pub: &[u8], ua_pub: &[u8], auth: &[u8], salt: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let ikm = hkdf(auth, ecdh, &[b"WebPush: info\0", ua_pub, as_pub], 32);
    let cek = hkdf(salt, &ikm, &[b"Content-Encoding: aes128gcm\0"], 16);
    let nonce = hkdf(salt, &ikm, &[b"Content-Encoding: nonce\0"], 12);
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &cek).expect("16-byte key"));
    let mut data = plain.to_vec();
    data.push(2); // the last (and only) record
    key.seal_in_place_append_tag(aead::Nonce::try_assume_unique_for_key(&nonce).expect("12-byte nonce"), aead::Aad::empty(), &mut data)
        .expect("a short message seals");
    let mut out = salt.to_vec();
    out.extend_from_slice(&4096u32.to_be_bytes());
    out.push(as_pub.len() as u8);
    out.extend_from_slice(as_pub);
    out.extend(data);
    out
}

/// Encrypt a message to one phone's keys, with a fresh key of ours for each message.
pub fn encrypt(ua_pub: &[u8], auth: &[u8], plain: &[u8]) -> anyhow::Result<Vec<u8>> {
    if ua_pub.len() != 65 || auth.len() != 16 { bail!("the phone's notification keys are not valid"); }
    if plain.len() > 3000 { bail!("notification too long"); }
    let rng = SystemRandom::new();
    let mine = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).map_err(|_| anyhow!("no random numbers"))?;
    let as_pub = mine.compute_public_key().map_err(|_| anyhow!("key"))?.as_ref().to_vec();
    let ecdh = agreement::agree_ephemeral(mine, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, ua_pub), |s| s.to_vec())
        .map_err(|_| anyhow!("the phone's notification key is not valid"))?;
    let mut salt = [0u8; 16];
    rng.fill(&mut salt).map_err(|_| anyhow!("no random numbers"))?;
    Ok(seal(&ecdh, &as_pub, ua_pub, auth, &salt, plain))
}

/// The Authorization header that proves the push comes from this Pi (RFC 8292).
fn vapid_header(key: &EcdsaKeyPair, endpoint: &str) -> anyhow::Result<String> {
    let aud = url::Url::parse(endpoint)?.origin().ascii_serialization();
    let msg = format!("{}.{}", B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#),
        B64.encode(json!({"aud": aud, "exp": now() as u64 + 12 * 3600, "sub": CONTACT}).to_string()));
    let sig = key.sign(&SystemRandom::new(), msg.as_bytes()).map_err(|_| anyhow!("signing failed"))?;
    Ok(format!("vapid t={msg}.{}, k={}", B64.encode(sig.as_ref()), B64.encode(key.public_key().as_ref())))
}

fn allowed_endpoint(e: &str) -> bool {
    let Ok(u) = url::Url::parse(e) else { return false };
    #[cfg(test)]
    if u.scheme() == "http" && u.host_str() == Some("127.0.0.1") { return true; }
    u.scheme() == "https" && u.port().is_none() && u.username().is_empty() && u.password().is_none()
        && u.host_str().map(|h| HOSTS.contains(&h) || HOST_SUFFIXES.iter().any(|s| h.ends_with(s))).unwrap_or(false)
}

fn service(endpoint: &str) -> &'static str {
    let h = url::Url::parse(endpoint).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_default();
    if h.ends_with("googleapis.com") { "Google (Chrome, Android)" } else if h.ends_with("apple.com") { "Apple (Safari, iPhone)" }
    else if h.ends_with("mozilla.com") { "Mozilla (Firefox)" } else if h.ends_with("windows.com") { "Microsoft (Edge)" } else { "test" }
}

/// Markdown read as plain text, cut to fit a notification.
fn plain_text(s: &str, n: usize) -> String {
    let t = s.trim().trim_start_matches("URGENT:").replace("**", "").replace("__", "").replace('`', "");
    let t = t.lines().map(|l| l.trim_start_matches('#').trim()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n");
    if t.chars().count() > n { format!("{}…", t.chars().take(n - 1).collect::<String>()) } else { t }
}

/// One message ready to go to one phone.
struct Out { endpoint: String, req: reqwest::RequestBuilder }

/// Send it, and keep what happened on the phone's row; a phone that unsubscribed is forgotten.
async fn send(store: Arc<crate::store::Store>, o: Out) -> Result<(), String> {
    let r = match tokio::time::timeout(Duration::from_secs(15), o.req.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("could not reach the push service: {}", e.without_url()))?,
        Err(_) => Err("the push service did not answer".to_string())?,
    };
    let code = r.status().as_u16();
    if (200..300).contains(&code) {
        store.exec("UPDATE push_subs SET last_ok=?, last_error='' WHERE endpoint=?", params![now(), o.endpoint]);
        return Ok(());
    }
    let why = format!("push service said {code}: {}", r.text().await.unwrap_or_default().chars().take(200).collect::<String>());
    if code == 404 || code == 410 {
        store.exec("DELETE FROM push_subs WHERE endpoint=?", params![o.endpoint]);
        return Err("this phone turned notifications off, so it was removed".into());
    }
    store.exec("UPDATE push_subs SET last_error=? WHERE endpoint=?", params![why, o.endpoint]);
    Err(why)
}

impl Broker {
    /// Our signing key, made the first time it is needed (it stays in the root-only database).
    fn vapid(&self) -> anyhow::Result<EcdsaKeyPair> {
        let rng = SystemRandom::new();
        if self.setting("push_vapid").is_empty() {
            let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).map_err(|_| anyhow!("no random numbers"))?;
            // two first uses at once keep the same key
            self.store.exec("INSERT OR IGNORE INTO settings VALUES('push_vapid',?)", params![B64.encode(doc.as_ref())]);
        }
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &B64.decode(self.setting("push_vapid"))?, &rng)
            .map_err(|_| anyhow!("the notification key is damaged"))
    }

    pub fn push_prefs(&self) -> Value {
        let mut r = json!({"reply": true, "background": true, "approval": true, "preview": true});
        if let Ok(Value::Object(o)) = serde_json::from_str(&self.setting("push")) {
            for (k, v) in o { if KINDS.contains(&k.as_str()) && v.is_boolean() { r[k] = v; } }
        }
        r
    }

    pub async fn handle_push(&self, caller: &str, m: &str, p: &Value) -> anyhow::Result<Value> {
        Ok(match m {
            "push.get" => {
                let phones = self.store.q("SELECT endpoint, created, who, name, last_ok, last_error FROM push_subs ORDER BY created", params![]);
                let phones: Vec<Value> = phones.into_iter().map(|mut r| { r["service"] = json!(service(r["endpoint"].as_str().unwrap_or(""))); r }).collect();
                json!({"key": B64.encode(self.vapid()?.public_key().as_ref()), "prefs": self.push_prefs(), "phones": phones})
            }
            "push.set" => {
                let mut v = self.push_prefs();
                for k in KINDS { if let Some(b) = p[*k].as_bool() { v[*k] = json!(b); } }
                self.set_setting("push", &v.to_string());
                v
            }
            "push.subscribe" => {
                let endpoint = p["endpoint"].as_str().unwrap_or("");
                if !allowed_endpoint(endpoint) { bail!("that is not a browser push service address"); }
                let key = B64.decode(p["keys"]["p256dh"].as_str().unwrap_or("").trim_end_matches('=')).unwrap_or_default();
                let auth = B64.decode(p["keys"]["auth"].as_str().unwrap_or("").trim_end_matches('=')).unwrap_or_default();
                encrypt(&key, &auth, b"check").context("the browser sent unusable notification keys")?;
                let n = self.store.one("SELECT count(*) n FROM push_subs WHERE endpoint<>?", params![endpoint]).and_then(|r| r["n"].as_u64()).unwrap_or(0);
                if n as usize >= MAX_PHONES { bail!("{MAX_PHONES} devices already get notifications; remove one first"); }
                let name: String = p["name"].as_str().unwrap_or("Phone").chars().take(60).collect();
                self.store.exec("INSERT INTO push_subs(endpoint,created,who,name,p256dh,auth) VALUES(?,?,?,?,?,?)
                    ON CONFLICT(endpoint) DO UPDATE SET who=excluded.who, name=excluded.name, p256dh=excluded.p256dh, auth=excluded.auth, last_error=''",
                    params![endpoint, now(), caller, name, B64.encode(&key), B64.encode(&auth)]);
                json!({"ok": true})
            }
            "push.remove" => json!({"ok": self.store.exec("DELETE FROM push_subs WHERE endpoint=?", params![p["endpoint"].as_str().unwrap_or("")]) == 1}),
            "push.test" => {
                let msg = json!({"title": self.agent_name(), "body": "Notifications work. This is how a message from me will show up.", "tag": "test", "url": "/", "kind": "test"});
                let outs = self.push_outs(&msg, false, 600);
                if outs.is_empty() { bail!("no device gets notifications yet"); }
                let sends = outs.into_iter().map(|o| { let (store, endpoint) = (self.store.clone(), o.endpoint.clone());
                    async move { json!({"endpoint": endpoint, "error": send(store, o).await.err()}) } });
                json!(futures_util::future::join_all(sends).await)
            }
            _ => bail!("unknown method {m}"),
        })
    }

    pub(crate) fn agent_name(&self) -> String { let n = self.setting("name"); if n.trim().is_empty() { "Tuse".into() } else { n } }

    /// The message, encrypted for every phone. Nothing when a phone's row is unusable.
    fn push_outs(&self, msg: &Value, urgent: bool, ttl: u64) -> Vec<Out> {
        let Ok(key) = self.vapid() else { return vec![] };
        let text = msg.to_string();
        self.store.q("SELECT endpoint, p256dh, auth FROM push_subs", params![]).into_iter().filter_map(|r| {
            let endpoint = r["endpoint"].as_str()?.to_string();
            if !allowed_endpoint(&endpoint) { return None; }
            let body = encrypt(&B64.decode(r["p256dh"].as_str()?).ok()?, &B64.decode(r["auth"].as_str()?).ok()?, text.as_bytes()).ok()?;
            let req = self.ctx.http_no_redirect.post(&endpoint).header("authorization", vapid_header(&key, &endpoint).ok()?)
                .header("content-encoding", "aes128gcm").header("content-type", "application/octet-stream")
                .header("ttl", ttl.to_string()).header("urgency", if urgent { "high" } else { "normal" }).body(body);
            Some(Out { endpoint, req })
        }).collect()
    }

    /// Tell the human's phones, if they want this kind of message. Never waits for the sending.
    /// `kind`: reply (an answer to them), background (the agent speaking first), approval.
    pub fn push(&self, kind: &str, title: &str, body: &str, chat: &str, tag: &str, urgent: bool, ttl: u64) {
        self.push_with(kind, title, body, chat, tag, urgent, ttl, &[]);
    }

    /// The same, with up to two answers the phone shows as buttons (only when previews are on: they give away the message).
    #[allow(clippy::too_many_arguments)]
    pub fn push_with(&self, kind: &str, title: &str, body: &str, chat: &str, tag: &str, urgent: bool, ttl: u64, answers: &[String]) {
        let prefs = self.push_prefs();
        if prefs[kind] != true { return; }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let body = if prefs["preview"] == true { plain_text(&self.policy.sentinel.redact(body), 240) }
            else if kind == "approval" { "Something is waiting for your OK.".into() } else { "You have a new message.".into() };
        let url = if chat.is_empty() { "/".to_string() } else { format!("/?chat={chat}") };
        // the agent's face: the raspberry in the mood of the message, unless the human picked another face
        let mood = if kind == "approval" { "asking" } else { "idle" };
        let icon = if self.setting("avatar").is_empty() { format!("/mascot/{mood}.png") } else { "/icon-192.png".into() };
        let answers: Vec<String> = if prefs["preview"] == true && kind != "approval" {
            answers.iter().map(|a| plain_text(&self.policy.sentinel.redact(a), 40)).filter(|a| !a.is_empty()).take(2).collect()
        } else { vec![] };
        let msg = json!({"title": plain_text(&self.policy.sentinel.redact(title), 80), "body": body, "tag": tag, "url": url, "kind": kind,
                         "icon": icon, "chat": chat, "answers": answers});
        for o in self.push_outs(&msg, urgent, ttl) {
            let store = self.store.clone();
            rt.spawn(async move { if let Err(e) = send(store, o).await { eprintln!("agentd: notification: {e}"); } });
        }
    }

    /// The agent's notify tool (the system watcher uses it for failures, a full disk, overheating).
    pub fn push_notify(&self, task_id: &str, args: &Value) {
        {
            let mut sent = NOTIFIED.lock().unwrap();
            sent.retain(|t| *t > now() - 3600.0);
            if sent.len() >= NOTIFY_PER_HOUR { return; }
            sent.push(now());
        }
        let chat = self.store.task(task_id).and_then(|t| t["chat_id"].as_str().map(String::from)).unwrap_or_default();
        let title = args["title"].as_str().filter(|t| !t.trim().is_empty()).map(String::from).unwrap_or_else(|| self.agent_name());
        self.push("background", &title, args["body"].as_str().unwrap_or(""), &chat, "notify", false, 86_400);
    }

    /// A turn ended with something for the human: notify them unless they are looking at it.
    pub fn push_finished(&self, t: &Value) {
        let (source, delivery) = (t["source"].as_str().unwrap_or(""), t["delivery"].as_str().unwrap_or(""));
        if t["status"] != "done" || !t["parent"].as_str().unwrap_or("").is_empty() { return; }
        let result = t["result"].as_str().unwrap_or("");
        if result.trim().is_empty() || source == "voice" { return; }
        let kind = if crate::budget::HUMAN.contains(&source) || (source == "handoff" && delivery.is_empty()) { "reply" }
            else if (delivery == "shown" || delivery == "urgent") && !crate::broker::nothing(result) { "background" } else { return };
        let chat = t["chat_id"].as_str().unwrap_or("main");
        let id = t["id"].as_str().unwrap_or("");
        // the tappable answers it offered under this reply
        let answers: Vec<String> = self.store.one("SELECT data FROM task_log WHERE task_id=? AND kind='options' ORDER BY ts DESC LIMIT 1", params![id])
            .and_then(|r| serde_json::from_str::<Value>(r["data"].as_str().unwrap_or("")).ok())
            .and_then(|d| d["choices"].as_array().map(|c| c.iter().filter_map(|x| x.as_str().map(String::from)).collect())).unwrap_or_default();
        self.push_with(kind, &self.agent_name(), result, chat, &format!("task-{id}"), delivery == "urgent", 86_400, &answers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Caller;

    fn d(s: &str) -> Vec<u8> { B64.decode(s.replace([' ', '\n'], "")).unwrap() }

    #[test]
    fn encryption_matches_the_standard() {
        // RFC 8291, appendix A
        let body = seal(&d("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs"),
            &d("BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"),
            &d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4"),
            &d("BTBZMqHH6r4Tts7J_aSIgg"), &d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap(), &d("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24"));
        let want = [d("DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"),
                    d("8pfeW0KbunFT06SuDKoJH9Ql87S1QUrdirN6GcG7sFz1y1sqLgVi1VhjVkHsUoEsbI_0LpXMuGvnzQ")].concat();
        assert_eq!(body, want);
    }

    /// What the phone does: agree on the key with ours from the header, open the record.
    fn open(ua: agreement::EphemeralPrivateKey, auth: &[u8], body: &[u8]) -> Vec<u8> {
        let ua_pub = ua.compute_public_key().unwrap().as_ref().to_vec();
        let (salt, as_pub, sealed) = (&body[..16], &body[21..86], &body[86..]);
        assert_eq!((&body[16..20], body[20]), (&4096u32.to_be_bytes()[..], 65));
        let ecdh = agreement::agree_ephemeral(ua, &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, as_pub), |s| s.to_vec()).unwrap();
        let ikm = hkdf(auth, &ecdh, &[b"WebPush: info\0", &ua_pub, as_pub], 32);
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &hkdf(salt, &ikm, &[b"Content-Encoding: aes128gcm\0"], 16)).unwrap());
        let mut data = sealed.to_vec();
        let plain = key.open_in_place(aead::Nonce::try_assume_unique_for_key(&hkdf(salt, &ikm, &[b"Content-Encoding: nonce\0"], 12)).unwrap(), aead::Aad::empty(), &mut data).unwrap();
        assert_eq!(plain.last(), Some(&2));
        plain[..plain.len() - 1].to_vec()
    }

    #[test]
    fn a_phone_can_open_what_we_send_and_the_signature_checks() {
        let rng = SystemRandom::new();
        let ua = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let ua_pub = ua.compute_public_key().unwrap().as_ref().to_vec();
        let body = encrypt(&ua_pub, &[7; 16], b"{\"title\":\"hi\"}").unwrap();
        assert_eq!(open(ua, &[7; 16], &body), b"{\"title\":\"hi\"}");
        assert!(encrypt(&ua_pub[..64], &[7; 16], b"x").is_err() && encrypt(&[4; 65], &[7; 16], b"x").is_err());

        let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, doc.as_ref(), &rng).unwrap();
        let h = vapid_header(&key, "https://fcm.googleapis.com/fcm/send/abc").unwrap();
        let (t, k) = h.strip_prefix("vapid t=").unwrap().split_once(", k=").unwrap();
        let (signed, sig) = t.rsplit_once('.').unwrap();
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, d(k)).verify(signed.as_bytes(), &d(sig)).unwrap();
        let claims: Value = serde_json::from_slice(&d(signed.split('.').nth(1).unwrap())).unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
    }

    #[test]
    fn only_browser_push_services_are_accepted() {
        for ok in ["https://fcm.googleapis.com/fcm/send/x", "https://wns2-by3p.notify.windows.com/w/?token=x", "https://web.push.apple.com/x", "https://updates.push.services.mozilla.com/wpush/v2/x"] {
            assert!(allowed_endpoint(ok), "{ok}");
        }
        for bad in ["http://fcm.googleapis.com/x", "https://fcm.googleapis.com.evil.net/x", "https://evil.net/notify.windows.com", "https://fcm.googleapis.com:8443/x",
                    "https://me@fcm.googleapis.com/x", "file:///etc/piagent/keys.env", "https://example.com/x"] {
            assert!(!allowed_endpoint(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_human_adds_phones_and_messages_reach_them_encrypted() {
        use axum::{body::Bytes, http::HeaderMap, routing::post, Router};
        let got: Arc<std::sync::Mutex<Vec<(HeaderMap, Bytes)>>> = Default::default();
        let g = got.clone();
        let app = Router::new().route("/push/{id}", post(move |axum::extract::Path(id): axum::extract::Path<String>, h: HeaderMap, b: Bytes| {
            let g = g.clone();
            async move { g.lock().unwrap().push((h, b)); if id == "gone" { axum::http::StatusCode::GONE } else { axum::http::StatusCode::CREATED } }
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/push", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

        let b = crate::broker::test_broker();
        let pi = Caller::Human("pi".into());
        let rng = SystemRandom::new();
        let ua = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let keys = json!({"p256dh": B64.encode(ua.compute_public_key().unwrap().as_ref()), "auth": B64.encode([9u8; 16])});
        // the agent cannot add a phone, nor anything that is not a push service
        assert!(b.handle(&Caller::Brain, "push.subscribe", json!({"endpoint": format!("{base}/a"), "keys": keys})).await.is_err());
        assert!(b.handle(&pi, "push.subscribe", json!({"endpoint": "https://evil.net/x", "keys": keys})).await.is_err());
        assert!(b.handle(&pi, "push.subscribe", json!({"endpoint": format!("{base}/a"), "keys": {"p256dh": "AAAA", "auth": "AAAA"}})).await.is_err());
        b.handle(&pi, "push.subscribe", json!({"endpoint": format!("{base}/a"), "keys": keys, "name": "Pixel"})).await.unwrap();
        let st = b.handle(&pi, "push.get", json!({})).await.unwrap();
        assert_eq!((st["phones"][0]["name"].as_str(), d(st["key"].as_str().unwrap()).len()), (Some("Pixel"), 65));

        // a reply to the human, with a secret that must not leave
        b.handle(&pi, "secret.set", json!({"name": "GH", "value": "hunter2hunter2", "tools": ["http_request"], "hosts": ["github.com"]})).await.unwrap();
        // the secret sits where the text is cut, and markdown around it is stripped: it is still kept out
        let long = format!("**Found it.** {} hunter2hunter2 and more", "x".repeat(215));
        b.store.exec("INSERT INTO tasks(id,created,updated,source,prompt,role,status,result,chat_id) VALUES('t1',1,1,'web','hi','','done',?,'c1')", params![long]);
        // the answers it offered become (at most two) buttons, with the secret kept out of them too
        b.store.log("t1", "options", &json!({"choices": ["Sweet, thanks", "Use hunter2hunter2", "Okay"]}));
        b.push_finished(&b.store.task("t1").unwrap());
        for _ in 0..50 { if !got.lock().unwrap().is_empty() { break } tokio::time::sleep(Duration::from_millis(20)).await; }
        let (h, body) = got.lock().unwrap().remove(0);
        assert_eq!((h["content-encoding"].to_str().unwrap(), h["urgency"].to_str().unwrap()), ("aes128gcm", "normal"));
        assert!(h["authorization"].to_str().unwrap().starts_with("vapid t="));
        let m: Value = serde_json::from_slice(&open(ua, &[9; 16], &body)).unwrap();
        assert_eq!((m["kind"].as_str(), m["url"].as_str(), m["tag"].as_str()), (Some("reply"), Some("/?chat=c1"), Some("task-t1")));
        assert!(m["body"].as_str().unwrap().starts_with("Found it.") && !m["body"].as_str().unwrap().contains("hunt"), "{m}");
        let answers: Vec<&str> = m["answers"].as_array().unwrap().iter().filter_map(|a| a.as_str()).collect();
        assert!(answers.len() == 2 && answers[0] == "Sweet, thanks" && !answers[1].contains("hunt"), "{answers:?}");
        assert_eq!((m["icon"].as_str(), m["chat"].as_str()), (Some("/mascot/idle.png"), Some("c1")));
        // a reply that starts with "Nothing" is still a reply
        b.store.exec("INSERT INTO tasks(id,created,updated,source,prompt,role,status,result) VALUES('t0',1,1,'web','calendar?','','done','Nothing tomorrow.')", params![]);
        b.push_finished(&b.store.task("t0").unwrap());
        for _ in 0..50 { if !got.lock().unwrap().is_empty() { break } tokio::time::sleep(Duration::from_millis(20)).await; }
        assert_eq!(got.lock().unwrap().drain(..).count(), 1);

        // what the human switched off stays quiet; helpers, failures and held messages never notify
        b.handle(&pi, "push.set", json!({"reply": false, "bogus": true})).await.unwrap();
        b.push_finished(&b.store.task("t1").unwrap());
        b.handle(&pi, "push.set", json!({"reply": true})).await.unwrap();
        for (id, src, status, delivery, parent) in [("t2", "goal", "done", "held", ""), ("t3", "web", "failed", "", ""), ("t4", "agent", "done", "", "t1"), ("t5", "goal", "done", "shown", ""), ("t6", "voice", "done", "", "")] {
            b.store.exec("INSERT INTO tasks(id,created,updated,source,prompt,role,status,result,delivery,parent) VALUES(?,1,1,?,'','',?,'Someone answered on the marketplace.',?,?)", params![id, src, status, delivery, parent]);
            b.push_finished(&b.store.task(id).unwrap());
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(got.lock().unwrap().len(), 1, "only the background message t5");
        assert!(b.push_prefs().get("bogus").is_none());
        b.store.exec("INSERT INTO tasks(id,created,updated,source,prompt,role,status,result,delivery) VALUES('t7',1,1,'goal','','','done','Nothing new.','shown')", params![]);
        b.push_finished(&b.store.task("t7").unwrap());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(got.lock().unwrap().len(), 1, "a check that found nothing stays quiet");

        // the notify tool reaches the phone too, a few times an hour
        let before = got.lock().unwrap().len();
        for _ in 0..(NOTIFY_PER_HOUR + 3) { b.push_notify("", &json!({"title": "Disk almost full", "body": "93% used"})); }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(got.lock().unwrap().len() - before, NOTIFY_PER_HOUR);

        // a phone that unsubscribed is forgotten
        let ua2 = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        b.handle(&pi, "push.subscribe", json!({"endpoint": format!("{base}/gone"), "keys": {"p256dh": B64.encode(ua2.compute_public_key().unwrap().as_ref()), "auth": B64.encode([1u8; 16])}})).await.unwrap();
        let r = b.handle(&pi, "push.test", json!({})).await.unwrap();
        assert!(r[0]["error"].is_null() && r[1]["error"].as_str().unwrap().contains("removed"), "{r}");
        assert_eq!(b.handle(&pi, "push.get", json!({})).await.unwrap()["phones"].as_array().unwrap().len(), 1);
        assert!(b.handle(&Caller::Brain, "push.test", json!({})).await.is_err());
        // removing a paired phone stops its notifications
        b.store.exec("UPDATE push_subs SET who='human:device:Pixel'", params![]);
        b.set_setting("devices", &json!({"dev1": {"name": "Pixel", "created": 1}}).to_string());
        b.handle(&pi, "device.remove", json!({"id": "dev1"})).await.unwrap();
        assert!(b.handle(&pi, "push.get", json!({})).await.unwrap()["phones"].as_array().unwrap().is_empty());
    }
}
