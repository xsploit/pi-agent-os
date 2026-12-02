//! Gmail and Outlook over their official REST APIs, with one shared set of
//! methods (the same as the IMAP module, mail.rs). Deleting means trash.
use anyhow::{bail, Context};
use base64::{engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD, URL_SAFE}, Engine};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;

/// (name, description, params, changes things)
pub const METHODS: &[(&str, &str, &str, bool)] = &[
    ("list", "Newest messages in a folder", "folder, unread, limit", false),
    ("search", "Search mail. Gmail and Outlook search syntax works for those accounts", "query, limit", false),
    ("read", "Read one message by id", "id", false),
    ("draft", "Save a draft (does not send)", "to, cc, subject, body, reply_to_id", true),
    ("send", "Send an email", "to, cc, bcc, subject, body, reply_to_id", true),
    ("mark", "Mark read or unread", "id, read", true),
    ("archive", "Archive a message", "id", true),
    ("trash", "Move a message to the trash", "id", true),
];

const MAX_BODY: usize = 40_000;
const GMAIL: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const GRAPH: &str = "https://graph.microsoft.com/v1.0/me";

fn s<'a>(p: &'a Value, k: &str) -> &'a str { p[k].as_str().unwrap_or("") }
fn limit(p: &Value) -> u64 { p["limit"].as_u64().unwrap_or(15).clamp(1, 50) }

/// Ids go into URL paths: only characters the two services use.
fn id(p: &Value, k: &str) -> anyhow::Result<String> {
    let v = s(p, k);
    if v.is_empty() || v.len() > 512 || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b)) { bail!("{k} is not a message id from this account"); }
    Ok(v.into())
}

/// One address list ("a@x, B <b@y>") as plain addresses; rejects header injection.
fn addresses(p: &Value, k: &str) -> anyhow::Result<Vec<String>> {
    let raw = match &p[k] { Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(","), v => v.as_str().unwrap_or("").to_string() };
    raw.split(',').map(str::trim).filter(|x| !x.is_empty()).map(|x| {
        let a = x.rsplit_once('<').map(|(_, a)| a.trim_end_matches('>')).unwrap_or(x).trim();
        let ok = a.len() <= 254 && a.split('@').count() == 2 && !a.starts_with('@') && !a.ends_with('@') && a.bytes().all(|b| b.is_ascii_graphic() && !b"<>()[],;:\\\"".contains(&b));
        if ok { Ok(a.to_string()) } else { bail!("'{}' is not an email address", x.chars().take(80).collect::<String>()) }
    }).collect()
}

/// One-time codes are for the human, not the model: hide short digit groups near code words.
pub fn hide_codes(t: &str) -> String {
    static W: OnceLock<Regex> = OnceLock::new();
    static D: OnceLock<Regex> = OnceLock::new();
    let words = W.get_or_init(|| Regex::new(r"(?i)\b(verification|security|one[- ]?time|login|log[- ]?in|sign[- ]?in|access|confirmation|auth\w*)\b[^\n]{0,40}\b(code|pin|passcode|password)\b|\b(otp|2fa|passcode)\b|\bcode\b[^\n]{0,20}\b(is|:)").unwrap());
    if !words.is_match(t) { return t.into(); }
    D.get_or_init(|| Regex::new(r"\b(\d{4,8}|\d{3}[- ]\d{3}|[A-Z]{1,3}-\d{4,8})\b").unwrap()).replace_all(t, "[code hidden]").into_owned()
}

pub fn html_to_text(h: &str) -> String {
    static R: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let rules = R.get_or_init(|| [
        (r"(?is)<!--.*?-->|<(script|style|head|title)\b.*?</(script|style|head|title)\s*>", ""),
        (r"(?i)<br\s*/?>|</(p|div|tr|li|h[1-6]|table)>", "\n"), (r"(?i)<li\b[^>]*>", "- "), (r"(?s)<[^>]*>", ""), (r"[ \t\u{a0}]+", " "), (r"\s*\n\s*\n\s*", "\n\n"),
    ].into_iter().map(|(a, b)| (Regex::new(a).unwrap(), b)).collect());
    let mut t = h.to_string();
    for (i, (r, to)) in rules.iter().enumerate() {
        if i == 4 { for (a, b) in [("&nbsp;", " "), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")] { t = t.replace(a, b); } }
        t = r.replace_all(&t, *to).into_owned();
    }
    t.trim().into()
}

async fn rest(http: &reqwest::Client, token: &str, method: reqwest::Method, url: &str, query: &[(&str, String)], body: Option<Value>) -> anyhow::Result<Value> {
    let sends = url.ends_with("/send") || url.ends_with("/sendMail");
    let mut rq = http.request(method, url).timeout(Duration::from_secs(40)).bearer_auth(token).query(query);
    if url.starts_with(GRAPH) { rq = rq.header("Prefer", "outlook.body-content-type=\"text\""); }
    if let Some(b) = body { rq = rq.json(&b); }
    let r = rq.send().await.map_err(|e| {
        let e = anyhow::Error::from(e.without_url());
        if sends { e.context("the outcome of this send is UNKNOWN: check the sent folder before trying again") } else { e }
    })?;
    let st = r.status();
    if st == reqwest::StatusCode::UNAUTHORIZED { return Err(crate::remote_mcp::NeedsAuth(String::new()).into()); }
    let text = r.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if st == reqwest::StatusCode::TOO_MANY_REQUESTS { bail!("the mail service is limiting requests; stop and try later, do not retry now"); }
    if !st.is_success() { bail!("mail service error {}: {}", st.as_u16(), v["error"]["message"].as_str().unwrap_or("no details").chars().take(300).collect::<String>()); }
    Ok(v)
}

pub async fn call(http: &reqwest::Client, kind: &str, token: &str, method: &str, p: &Value) -> anyhow::Result<Value> {
    match kind {
        "gmail" => gmail(http, token, method, p).await,
        "outlook" => outlook(http, token, method, p).await,
        _ => bail!("not a mail account"),
    }
}

// ---------------------------------------------------------------- Gmail
fn header(m: &Value, name: &str) -> String {
    m["payload"]["headers"].as_array().into_iter().flatten().find(|h| s(h, "name").eq_ignore_ascii_case(name)).map(|h| s(h, "value").to_string()).unwrap_or_default()
}

fn gmail_text(part: &Value, want: &str) -> Option<String> {
    if s(part, "mimeType") == want && s(part, "filename").is_empty() {
        let d = s(&part["body"], "data").trim_end_matches('=');
        if let Ok(b) = URL_SAFE_NO_PAD.decode(d) { return Some(String::from_utf8_lossy(&b).into_owned()); }
    }
    part["parts"].as_array().into_iter().flatten().find_map(|x| gmail_text(x, want))
}

fn gmail_files(part: &Value, out: &mut Vec<Value>) {
    if !s(part, "filename").is_empty() { out.push(json!({"name": part["filename"], "mime": part["mimeType"], "size": part["body"]["size"]})); }
    for x in part["parts"].as_array().into_iter().flatten() { gmail_files(x, out); }
}

fn gmail_row(m: &Value) -> Value {
    json!({"id": m["id"], "from": header(m, "From"), "to": header(m, "To"), "subject": hide_codes(&header(m, "Subject")), "date": header(m, "Date"),
           "unread": m["labelIds"].as_array().map(|l| l.iter().any(|x| x == "UNREAD")).unwrap_or(false), "preview": hide_codes(&html_to_text(s(m, "snippet")))})
}

async fn gmail(http: &reqwest::Client, token: &str, method: &str, p: &Value) -> anyhow::Result<Value> {
    use reqwest::Method as M;
    let get = |path: String, q: Vec<(&'static str, String)>| async move { rest(http, token, M::GET, &format!("{GMAIL}{path}"), &q, None).await };
    let modify = |id: String, add: Value, del: Value| async move {
        rest(http, token, M::POST, &format!("{GMAIL}/messages/{id}/modify"), &[], Some(json!({"addLabelIds": add, "removeLabelIds": del}))).await.map(|_| json!({"ok": true}))
    };
    Ok(match method {
        "list" | "search" => {
            let q = if method == "search" { s(p, "query").to_string() } else {
                format!("in:{} {}", if s(p, "folder").is_empty() { "inbox".into() } else { s(p, "folder").to_lowercase() }, if p["unread"] == true { "is:unread" } else { "" })
            };
            let l = get("/messages".into(), vec![("q", q), ("maxResults", limit(p).to_string())]).await?;
            let mut rows = vec![];
            for m in l["messages"].as_array().into_iter().flatten() {
                let m = get(format!("/messages/{}", id(m, "id")?), vec![("format", "metadata".into())]).await?;
                rows.push(gmail_row(&m));
            }
            json!(rows)
        }
        "read" => {
            let m = get(format!("/messages/{}", id(p, "id")?), vec![("format", "full".into())]).await?;
            let body = gmail_text(&m["payload"], "text/plain").or_else(|| gmail_text(&m["payload"], "text/html").map(|h| html_to_text(&h))).unwrap_or_default();
            let mut files = vec![];
            gmail_files(&m["payload"], &mut files);
            let mut r = gmail_row(&m);
            r["body"] = json!(hide_codes(&body.chars().take(MAX_BODY).collect::<String>()));
            r["attachments"] = json!(files);
            r
        }
        "draft" | "send" => {
            let mut thread = Value::Null;
            let mut refs = String::new();
            if !s(p, "reply_to_id").is_empty() {
                let m = get(format!("/messages/{}", id(p, "reply_to_id")?), vec![("format", "metadata".into())]).await?;
                thread = m["threadId"].clone();
                refs = header(&m, "Message-ID");
            }
            let mut msg = json!({"raw": URL_SAFE.encode(mime(p, &refs)?)});
            if !thread.is_null() { msg["threadId"] = thread; }
            let r = if method == "send" { rest(http, token, M::POST, &format!("{GMAIL}/messages/send"), &[], Some(msg)).await? }
                    else { rest(http, token, M::POST, &format!("{GMAIL}/drafts"), &[], Some(json!({"message": msg}))).await? };
            json!({"ok": true, "id": r["id"], "status": if method == "send" { "sent" } else { "draft saved, NOT sent" }})
        }
        "mark" => if p["read"] == false { modify(id(p, "id")?, json!(["UNREAD"]), json!([])).await? } else { modify(id(p, "id")?, json!([]), json!(["UNREAD"])).await? },
        "archive" => modify(id(p, "id")?, json!([]), json!(["INBOX"])).await?,
        "trash" => { rest(http, token, M::POST, &format!("{GMAIL}/messages/{}/trash", id(p, "id")?), &[], Some(json!({}))).await?; json!({"ok": true}) }
        _ => bail!("unknown mail method {method}"),
    })
}

/// A plain-text UTF-8 message. The service adds From and Date.
fn mime(p: &Value, reply_to: &str) -> anyhow::Result<String> {
    let mut h = String::new();
    for (k, name) in [("to", "To"), ("cc", "Cc"), ("bcc", "Bcc")] {
        let a = addresses(p, k)?;
        if k == "to" && a.is_empty() { bail!("'to' needs at least one address"); }
        if !a.is_empty() { h.push_str(&format!("{name}: {}\r\n", a.join(",\r\n "))); }
    }
    let subject = s(p, "subject");
    if subject.chars().any(char::is_control) { bail!("the subject must be one line"); }
    // RFC 2047 words are at most 75 characters: 30 chars of up to 4... keep 11 characters per word
    let words: Vec<String> = subject.chars().collect::<Vec<_>>().chunks(11).map(|c| format!("=?UTF-8?B?{}?=", STANDARD.encode(c.iter().collect::<String>()))).collect();
    h.push_str(&format!("Subject: {}\r\n", words.join("\r\n ")));
    if !reply_to.is_empty() {
        if reply_to.chars().any(|c| c.is_control()) { bail!("bad message id in the original mail"); }
        h.push_str(&format!("In-Reply-To: {reply_to}\r\nReferences: {reply_to}\r\n"));
    }
    h.push_str("MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    for l in STANDARD.encode(s(p, "body").replace("\r\n", "\n").replace('\n', "\r\n")).as_bytes().chunks(76) { h.push_str(std::str::from_utf8(l)?); h.push_str("\r\n"); }
    Ok(h)
}

// ---------------------------------------------------------------- Outlook (Microsoft Graph)
fn people(v: &Value) -> String {
    v.as_array().into_iter().flatten().map(|x| s(&x["emailAddress"], "address").to_string()).collect::<Vec<_>>().join(", ")
}
fn outlook_row(m: &Value) -> Value {
    json!({"id": m["id"], "from": m["from"]["emailAddress"]["address"], "to": people(&m["toRecipients"]), "subject": hide_codes(s(m, "subject")),
           "date": m["receivedDateTime"], "unread": m["isRead"] == false, "preview": hide_codes(s(m, "bodyPreview"))})
}

async fn outlook(http: &reqwest::Client, token: &str, method: &str, p: &Value) -> anyhow::Result<Value> {
    use reqwest::Method as M;
    const FIELDS: &str = "id,from,toRecipients,subject,receivedDateTime,isRead,bodyPreview";
    let call = |m: M, path: String, q: Vec<(&'static str, String)>, b: Option<Value>| async move { rest(http, token, m, &format!("{GRAPH}{path}"), &q, b).await };
    let moved = |id: String, to: &'static str| async move {
        rest(http, token, M::POST, &format!("{GRAPH}/messages/{id}/move"), &[], Some(json!({"destinationId": to}))).await.map(|_| json!({"ok": true}))
    };
    Ok(match method {
        "list" => {
            let folder = match s(p, "folder").to_lowercase().as_str() {
                "" | "inbox" => "inbox", "sent" | "sentitems" => "sentitems", "drafts" => "drafts", "trash" | "deleted" | "deleteditems" => "deleteditems",
                "junk" | "spam" | "junkemail" => "junkemail", "archive" => "archive", f => bail!("unknown folder {f}; use inbox, sent, drafts, trash, junk or archive"),
            };
            let mut q = vec![("$top", limit(p).to_string()), ("$select", FIELDS.into())];
            // Graph refuses this filter together with a sort on another field; newest first is the default
            if p["unread"] == true { q.push(("$filter", "isRead eq false".into())); }
            let r = call(M::GET, format!("/mailFolders/{folder}/messages"), q, None).await?;
            json!(r["value"].as_array().into_iter().flatten().map(outlook_row).collect::<Vec<_>>())
        }
        "search" => {
            let q = s(p, "query").replace(['"', '\\'], " ");
            if q.trim().is_empty() { bail!("query is empty"); }
            let r = call(M::GET, "/messages".into(), vec![("$search", format!("\"{q}\"")), ("$top", limit(p).to_string()), ("$select", FIELDS.into())], None).await?;
            json!(r["value"].as_array().into_iter().flatten().map(outlook_row).collect::<Vec<_>>())
        }
        "read" => {
            let i = id(p, "id")?;
            let m = call(M::GET, format!("/messages/{i}"), vec![("$select", format!("{FIELDS},body,hasAttachments"))], None).await?;
            let mut r = outlook_row(&m);
            let b = s(&m["body"], "content");
            let b = if s(&m["body"], "contentType") == "html" { html_to_text(b) } else { b.to_string() };
            r["body"] = json!(hide_codes(&b.chars().take(MAX_BODY).collect::<String>()));
            if m["hasAttachments"] == true {
                let a = call(M::GET, format!("/messages/{i}/attachments"), vec![("$select", "name,contentType,size".into())], None).await?;
                r["attachments"] = json!(a["value"].as_array().into_iter().flatten().map(|x| json!({"name": x["name"], "mime": x["contentType"], "size": x["size"]})).collect::<Vec<_>>());
            }
            r
        }
        "draft" | "send" => {
            let list = |k: &str| addresses(p, k).map(|a| json!(a.iter().map(|x| json!({"emailAddress": {"address": x}})).collect::<Vec<_>>()));
            let to = list("to")?;
            if to.as_array().map(|a| a.is_empty()).unwrap_or(true) { bail!("'to' needs at least one address"); }
            let msg = json!({"subject": s(p, "subject"), "body": {"contentType": "text", "content": s(p, "body")}, "toRecipients": to, "ccRecipients": list("cc")?, "bccRecipients": list("bcc")?});
            if s(p, "reply_to_id").is_empty() && method == "send" {
                call(M::POST, "/sendMail".into(), vec![], Some(json!({"message": msg}))).await?;
                return Ok(json!({"ok": true, "status": "sent"}));
            }
            // a reply is a threaded draft whose recipients and text are then set to exactly what was approved
            let d = if s(p, "reply_to_id").is_empty() { call(M::POST, "/messages".into(), vec![], Some(msg)).await? } else {
                let d = call(M::POST, format!("/messages/{}/createReply", id(p, "reply_to_id")?), vec![], Some(json!({}))).await?;
                call(M::PATCH, format!("/messages/{}", id(&d, "id")?), vec![], Some(msg)).await?
            };
            if method == "send" { call(M::POST, format!("/messages/{}/send", id(&d, "id")?), vec![], None).await?; }
            json!({"ok": true, "id": d["id"], "status": if method == "send" { "sent" } else { "draft saved, NOT sent" }})
        }
        "mark" => { call(M::PATCH, format!("/messages/{}", id(p, "id")?), vec![], Some(json!({"isRead": p["read"] != false}))).await?; json!({"ok": true}) }
        "archive" => moved(id(p, "id")?, "archive").await?,
        "trash" => moved(id(p, "id")?, "deleteditems").await?,
        _ => bail!("unknown mail method {method}"),
    })
}

/// Who the account belongs to, shown to the human after sign-in.
pub async fn whoami(http: &reqwest::Client, kind: &str, token: &str) -> anyhow::Result<String> {
    let v = if kind == "gmail" { rest(http, token, reqwest::Method::GET, &format!("{GMAIL}/profile"), &[], None).await?["emailAddress"].clone() } else {
        let me = rest(http, token, reqwest::Method::GET, GRAPH, &[], None).await?;
        if me["mail"].is_string() { me["mail"].clone() } else { me["userPrincipalName"].clone() }
    };
    v.as_str().map(String::from).context("the mail service did not say whose account this is")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn codes_are_hidden_but_ordinary_numbers_stay() {
        assert_eq!(hide_codes("Your verification code is 482913."), "Your verification code is [code hidden].");
        assert_eq!(hide_codes("Use code: G-482913 to sign in"), "Use code: [code hidden] to sign in");
        assert_eq!(hide_codes("Order 482913 ships Friday"), "Order 482913 ships Friday");
    }
    #[test] fn addresses_reject_injection() {
        assert_eq!(addresses(&json!({"to": "A <a@x.io>, b@y.io"}), "to").unwrap(), ["a@x.io", "b@y.io"]);
        for bad in ["a@x.io\r\nBcc: z@z.io", "nobody", "a@b@c", "a b@x.io"] { assert!(addresses(&json!({"to": bad}), "to").is_err(), "{bad:?}"); }
        assert!(mime(&json!({"to": "a@x.io", "subject": "x\r\nBcc: z@z.io"}), "").is_err());
        assert!(mime(&json!({"subject": "x"}), "").is_err());
    }
    #[test] fn mime_is_wellformed() {
        let m = mime(&json!({"to": "a@x.io", "subject": "Grüße 🥃 from the park, a fairly long subject line", "body": "hi\nthere"}), "<1@x>").unwrap();
        assert!(m.contains("In-Reply-To: <1@x>\r\n") && m.lines().all(|l| l.len() <= 78), "{m}");
        assert_eq!(STANDARD.decode(m.split("\r\n\r\n").nth(1).unwrap().trim()).unwrap(), b"hi\r\nthere");
    }
    #[test] fn ids_cannot_change_the_endpoint() {
        assert!(id(&json!({"id": "18c-_A="}), "id").is_ok());
        for bad in ["", "../drafts", "a/b", "a?x=1", "a%2f"] { assert!(id(&json!({"id": bad}), "id").is_err(), "{bad}"); }
    }
    #[test] fn html_becomes_text() {
        assert_eq!(html_to_text("<head><title>x</title></head><p>Hi&nbsp;<b>you</b></p><script>bad()</script><ul><li>one</li></ul>"), "Hi you\n- one");
        assert_eq!(html_to_text("&lt;b&gt;"), "<b>");
    }
    #[test] fn gmail_bodies_are_found_in_nested_parts() {
        let p = json!({"mimeType": "multipart/mixed", "parts": [{"mimeType": "multipart/alternative", "parts": [{"mimeType": "text/plain", "filename": "", "body": {"data": "aGk="}}]}, {"mimeType": "text/plain", "filename": "a.txt", "body": {"size": 3}}]});
        assert_eq!(gmail_text(&p, "text/plain").unwrap(), "hi");
        let mut f = vec![];
        gmail_files(&p, &mut f);
        assert_eq!(f[0]["name"], "a.txt");
    }
}
