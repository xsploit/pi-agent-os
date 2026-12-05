//! Gmail and Outlook over their official REST APIs, with one shared set of
//! methods (the same as the IMAP module, mail.rs). Deleting means trash.
//! The calendar methods work on the account's main calendar and never touch other
//! people: attendees cannot be added, and events that have some are left alone.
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
    ("mark", "Mark read or unread. Several at once: ids (a list, up to 50) instead of id", "id or ids, read", true),
    ("archive", "Archive a message. Several at once: ids (a list, up to 50) instead of id", "id or ids", true),
    ("trash", "Move a message to the trash. Several at once: ids (a list, up to 50) instead of id", "id or ids", true),
];

/// Gmail and Outlook only.
pub const CALENDAR: &[(&str, &str, &str, bool)] = &[
    ("calendar_list", "Events between two times (default: the next 7 days). Times like 2026-12-03T14:00 are this device's local time; a plain date in `to` includes that day", "from, to", false),
    ("calendar_add", "Add an event. Start and end are both times, or both dates for all-day events (end = the first day after it). Nobody can be invited", "title, start, end, location, notes", true),
    ("calendar_update", "Change an event by id; only the given fields change, start and end go together", "id, title, start, end, location, notes", true),
    ("calendar_delete", "Delete an event by id", "id", true),
];
/// Sign-ins made before the calendar existed lack the scope.
pub const NO_CALENDAR: &str = "calendar access was not granted when this account was signed in; the human has to reconnect it in Settings > Accounts (mail keeps working)";

/// Google's services: Gmail, or Google Calendar on its own (connected through Composio).
pub fn google(kind: &str) -> bool { kind == "gmail" || kind == "google_calendar" }

/// The scope a sign-in must include for the calendar methods.
pub fn has_calendar(kind: &str, scope: &str) -> bool {
    let scope = scope.to_lowercase();
    scope.split_whitespace().any(|x| match google(kind) { true => x.ends_with("/auth/calendar.events"), _ => x.rsplit('/').next() == Some("calendars.readwrite") })
}

const MAX_BODY: usize = 40_000;
/// One look of the inbox watch: at most this many pages of 50 and new Gmail messages in detail.
const WATCH_PAGES: usize = 10;
const WATCH_NEW: usize = 100;
const GCAL: &str = "https://www.googleapis.com/calendar/v3/calendars/primary";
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

/// How a mail call reaches the service: with the account's own token, or through Composio.
pub enum Auth<'a> { Bearer(&'a str), Composio(&'a crate::composio::Route) }

async fn rest(http: &reqwest::Client, token: &Auth<'_>, method: reqwest::Method, url: &str, query: &[(&str, String)], body: Option<Value>) -> anyhow::Result<Value> {
    rest_if(http, token, method, url, query, body, "").await
}

/// `version` (an ETag): only act if the thing is still exactly that version.
async fn rest_if(http: &reqwest::Client, token: &Auth<'_>, method: reqwest::Method, url: &str, query: &[(&str, String)], body: Option<Value>, version: &str) -> anyhow::Result<Value> {
    let changes = method != reqwest::Method::GET;
    let unknown = |e: anyhow::Error| if changes { e.context("the outcome of this change is UNKNOWN: check (for mail, the sent folder) before trying again") } else { e };
    let (st, v) = match token {
        Auth::Bearer(token) => {
            let mut rq = http.request(method, url).timeout(Duration::from_secs(40)).bearer_auth(token).query(query);
            if url.starts_with(GRAPH) { rq = rq.header("Prefer", "outlook.body-content-type=\"text\""); }
            if !version.is_empty() { rq = rq.header("If-Match", version); }
            if let Some(b) = body { rq = rq.json(&b); }
            let r = rq.send().await.map_err(|e| unknown(e.without_url().into()))?;
            let st = r.status().as_u16();
            if st == 401 { return Err(crate::remote_mcp::NeedsAuth(String::new()).into()); }
            (st, serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or(Value::Null))
        }
        Auth::Composio(route) => {
            let url = if query.is_empty() { reqwest::Url::parse(url)? } else { reqwest::Url::parse_with_params(url, query)? };
            crate::composio::proxy(http, route, method.as_str(), url.as_str(), body, version).await.map_err(|e| if e.downcast_ref::<crate::remote_mcp::NeedsAuth>().is_some() { e } else { unknown(e) })?
        }
    };
    if st == 401 { return Err(crate::remote_mcp::NeedsAuth(String::new()).into()); }
    if st == 412 { bail!("it was changed by someone else meanwhile; nothing was done. Look again first"); }
    if st == 429 { bail!("the mail service is limiting requests; stop and try later, do not retry now"); }
    if !(200..300).contains(&st) { bail!("mail service error {st}: {}", v["error"]["message"].as_str().unwrap_or("no details").chars().take(300).collect::<String>()); }
    Ok(v)
}

pub async fn call(http: &reqwest::Client, kind: &str, token: &Auth<'_>, method: &str, p: &Value) -> anyhow::Result<Value> {
    if method.starts_with("calendar_") { return calendar(http, if google(kind) { GCAL } else { GRAPH }, kind, token, method, p).await; }
    match kind {
        "gmail" => gmail(http, token, method, p).await,
        "outlook" => outlook(http, token, method, p).await,
        _ => bail!("this account has no mail; only its calendar"),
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

async fn gmail(http: &reqwest::Client, token: &Auth<'_>, method: &str, p: &Value) -> anyhow::Result<Value> {
    use reqwest::Method as M;
    let get = |path: String, q: Vec<(&'static str, String)>| async move { rest(http, token, M::GET, &format!("{GMAIL}{path}"), &q, None).await };
    let modify = |id: String, add: Value, del: Value| async move {
        rest(http, token, M::POST, &format!("{GMAIL}/messages/{id}/modify"), &[], Some(json!({"addLabelIds": add, "removeLabelIds": del}))).await.map(|_| json!({"ok": true}))
    };
    Ok(match method {
        "list" | "search" => {
            let q = if method == "search" { s(p, "query").to_string() } else {
                // `since` (unix seconds) and `known` (ids to return without details) keep the inbox watch cheap
                format!("in:{} {} {}", if s(p, "folder").is_empty() { "inbox".into() } else { s(p, "folder").to_lowercase() }, if p["unread"] == true { "is:unread" } else { "" },
                    p["since"].as_i64().map(|t| format!("after:{t}")).unwrap_or_default())
            };
            let watch = p["watch"] == true;
            // a backlog bigger than one look is read on from where the last look stopped
            let (mut rows, mut page, mut fresh, mut more) = (vec![], if watch { s(p, "cursor").to_string() } else { String::new() }, 0, false);
            let mut resume = String::new();
            for _ in 0..if watch { WATCH_PAGES } else { 1 } {
                let mut query = vec![("q", q.clone()), ("maxResults", limit(p).to_string())];
                if !page.is_empty() { query.push(("pageToken", page.clone())); }
                resume = page.clone();
                let l = get("/messages".into(), query).await?;
                for m in l["messages"].as_array().into_iter().flatten() {
                    if p["known"].as_array().map(|k| k.contains(&m["id"])).unwrap_or(false) { rows.push(json!({"id": m["id"]})); continue; }
                    if watch && fresh == WATCH_NEW { more = true; break; } // the rest comes with the next look
                    fresh += 1;
                    let m = get(format!("/messages/{}", id(m, "id")?), vec![("format", "metadata".into())]).await?;
                    rows.push(gmail_row(&m));
                }
                if more { break; } // stopped inside this page: the next look reads it again (known ones are skipped)
                page = s(&l, "nextPageToken").to_string();
                resume = page.clone();
                if page.is_empty() { break; }
            }
            if watch { json!({"messages": rows, "more": more || !page.is_empty(), "cursor": if more || !page.is_empty() { resume } else { String::new() }}) } else { json!(rows) }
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

async fn outlook(http: &reqwest::Client, token: &Auth<'_>, method: &str, p: &Value) -> anyhow::Result<Value> {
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
            let filter: Vec<String> = [(p["unread"] == true).then(|| "isRead eq false".into()), p["since"].as_i64().map(|t| format!("receivedDateTime ge {}", iso(t)))].into_iter().flatten().collect();
            if !filter.is_empty() { q.push(("$filter", filter.join(" and "))); }
            let watch = p["watch"] == true;
            let (mut rows, mut more) = (vec![], false);
            let start: u64 = if watch { s(p, "cursor").parse().unwrap_or(0) } else { 0 };
            let mut next = start;
            for n in 0..if watch { WATCH_PAGES as u64 } else { 1 } {
                let mut q = q.clone();
                let skip = start + n * limit(p);
                if skip > 0 { q.push(("$skip", skip.to_string())); }
                next = skip + limit(p);
                let r = call(M::GET, format!("/mailFolders/{folder}/messages"), q, None).await?;
                rows.extend(r["value"].as_array().into_iter().flatten().map(outlook_row));
                more = r["@odata.nextLink"].is_string();
                if !more { break; }
            }
            if watch { json!({"messages": rows, "more": more, "cursor": if more { next.to_string() } else { String::new() }}) } else { json!(rows) }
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

// ---------------------------------------------------------------- calendar
fn iso(t: i64) -> String { mail_parser::DateTime::from_timestamp(t).to_rfc3339() }

/// A date ("2026-12-03") or a time, local unless it carries an offset: (unix seconds, is a date).
pub fn when(text: &str) -> anyhow::Result<(i64, bool)> {
    static R: OnceLock<Regex> = OnceLock::new();
    let c = R.get_or_init(|| Regex::new(r"^(\d{4})-(\d\d)-(\d\d)(?:[T ](\d\d):(\d\d)(?::(\d\d)(?:\.\d+)?)?(Z|[+-]\d\d:?\d\d)?)?$").unwrap())
        .captures(text.trim()).with_context(|| format!("'{}' is not a date like 2026-12-03 or a time like 2026-12-03T14:00", text.chars().take(40).collect::<String>()))?;
    let n = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i32>().ok()).unwrap_or(0);
    // SAFETY: both calls only read and write this local struct
    let (utc, local) = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec) = (n(1) - 1900, n(2) - 1, n(3), n(4), n(5), n(6));
        let mut l = tm;
        l.tm_isdst = -1;
        let utc = libc::timegm(&mut tm);
        // the 30th of February becomes another day instead of failing
        if (tm.tm_mon, tm.tm_mday, tm.tm_hour, tm.tm_min) != (n(2) - 1, n(3), n(4), n(5)) { bail!("'{text}' does not exist"); }
        (utc, libc::mktime(&mut l))
    };
    Ok((match c.get(7).map(|m| m.as_str()) {
        None => local,
        Some("Z") => utc,
        Some(o) => { let d: i64 = o[1..].replace(':', "").parse()?; utc - (if o.starts_with('-') { -1 } else { 1 }) * (d / 100 * 3600 + d % 100 * 60) }
    }, c.get(4).is_none()))
}

/// The service's JSON for the given fields; a change leaves the others alone.
fn event_body(kind: &str, p: &Value, new: bool) -> anyhow::Result<Value> {
    let g = google(kind);
    let mut e = json!({});
    if new && s(p, "title").trim().is_empty() { bail!("title is required"); }
    if p["title"].is_string() { e[if g { "summary" } else { "subject" }] = p["title"].clone(); }
    if p["location"].is_string() { e["location"] = if g { p["location"].clone() } else { json!({"displayName": p["location"]}) }; }
    if p["notes"].is_string() { if g { e["description"] = p["notes"].clone() } else { e["body"] = json!({"contentType": "text", "content": p["notes"]}) } }
    if new || !s(p, "start").is_empty() || !s(p, "end").is_empty() {
        let (a, b) = (when(s(p, "start")).context("start")?, when(s(p, "end")).context("end")?);
        if a.1 != b.1 { bail!("start and end must both be times or both be dates"); }
        if b.0 <= a.0 { bail!("the end must be after the start (for all-day events: the first day after it)"); }
        for (k, t) in [("start", a.0), ("end", b.0)] {
            e[k] = match (g, a.1) {
                (true, true) => json!({"date": s(p, k).trim()}),
                (true, false) => json!({"dateTime": iso(t)}),
                (false, true) => json!({"dateTime": format!("{}T00:00:00", s(p, k).trim()), "timeZone": "UTC"}),
                (false, false) => json!({"dateTime": iso(t).trim_end_matches('Z'), "timeZone": "UTC"}),
            };
            // a change may switch between timed and all-day
            if g && !new { e[k][if a.1 { "dateTime" } else { "date" }] = Value::Null; }
        }
        if !g { e["isAllDay"] = json!(a.1); }
    }
    if e == json!({}) { bail!("nothing to change"); }
    Ok(e)
}

fn event_row(kind: &str, e: &Value) -> Value {
    let notes = |t: &str| t.chars().take(1000).collect::<String>();
    let others = e["attendees"].as_array().map(|a| a.len()).unwrap_or(0);
    if google(kind) {
        let t = |k: &str| if e[k]["date"].is_string() { e[k]["date"].clone() } else { e[k]["dateTime"].clone() };
        return json!({"id": e["id"], "title": e["summary"], "start": t("start"), "end": t("end"), "all_day": e["start"]["date"].is_string(),
                      "location": e["location"], "notes": notes(&html_to_text(s(e, "description"))), "attendees": others});
    }
    let day = e["isAllDay"] == true;
    // Graph answers in UTC, without saying so in the text
    let t = |k: &str| { let d = s(&e[k], "dateTime"); if day { d.chars().take(10).collect::<String>() } else { format!("{}Z", d.chars().take(19).collect::<String>()) } };
    json!({"id": e["id"], "title": e["subject"], "start": t("start"), "end": t("end"), "all_day": day, "location": e["location"]["displayName"], "notes": notes(s(e, "bodyPreview")), "attendees": others})
}

async fn calendar(http: &reqwest::Client, base: &str, kind: &str, token: &Auth<'_>, method: &str, p: &Value) -> anyhow::Result<Value> {
    use reqwest::Method as M;
    let known = CALENDAR.iter().find(|m| m.0 == method).with_context(|| format!("unknown calendar method {method}"))?.2;
    // an ignored field would make the human approve something that does not happen (attendees above all)
    if let Some(k) = p.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !known.split(", ").any(|x| x == *k)) { bail!("{method} has no parameter '{k}' (only: {known}). Nobody can be invited"); }
    let g = google(kind);
    let call = |m: M, path: String, q: Vec<(&'static str, String)>, b: Option<Value>| async move {
        rest(http, token, m, &format!("{base}{path}"), &q, b).await.map_err(|e| {
            let t = e.to_string().to_lowercase();
            if t.contains("error 403") && (!g || t.contains("insufficient")) { anyhow::anyhow!(NO_CALENDAR) } else { e }
        })
    };
    // Google mails nobody; Graph has no such switch, but it only mails attendees and those events are refused
    let quiet = || if g { vec![("sendUpdates", "none".to_string())] } else { vec![] };
    if method == "calendar_list" {
        let from = if s(p, "from").is_empty() { crate::store::now() as i64 } else { when(s(p, "from")).context("from")?.0 };
        let to = if s(p, "to").is_empty() { from + 7 * 86400 } else { let (t, date) = when(s(p, "to")).context("to")?; t + if date { 86400 } else { 0 } };
        if to <= from { bail!("'to' must be after 'from'"); }
        let (mut rows, mut page, mut more) = (vec![], String::new(), false);
        for n in 0..10 {
            let mut q = if g { vec![("timeMin", iso(from)), ("timeMax", iso(to)), ("singleEvents", "true".into()), ("orderBy", "startTime".into()), ("maxResults", "100".into())] } else { vec![("startDateTime", iso(from)), ("endDateTime", iso(to)), ("$orderby", "start/dateTime".into()), ("$top", "100".into()),
                ("$select", "id,subject,start,end,isAllDay,location,bodyPreview,attendees".into())] };
            if g && !page.is_empty() { q.push(("pageToken", page.clone())); }
            if !g && n > 0 { q.push(("$skip", (n * 100).to_string())); }
            let r = call(M::GET, if g { "/events" } else { "/calendarView" }.into(), q, None).await?;
            rows.extend(r[if g { "items" } else { "value" }].as_array().into_iter().flatten().map(|e| event_row(kind, e)));
            page = s(&r, "nextPageToken").to_string();
            more = !page.is_empty() || r["@odata.nextLink"].is_string();
            if !more { break; }
        }
        return Ok(json!({"events": rows, "more": more}));
    }
    if method == "calendar_add" {
        let e = call(M::POST, "/events".into(), quiet(), Some(event_body(kind, p, true)?)).await?;
        return Ok(json!({"ok": true, "event": event_row(kind, &e)}));
    }
    let path = format!("/events/{}", id(p, "id")?);
    let body = if method == "calendar_update" { Some(event_body(kind, p, false)?) } else { None };
    let old = call(M::GET, path.clone(), vec![], None).await?;
    if old["attendees"].as_array().map(|a| !a.is_empty()).unwrap_or(false) { bail!("this event has other attendees, so only the human may change it; nothing was done"); }
    let version = s(&old, if g { "etag" } else { "@odata.etag" });
    if version.is_empty() { bail!("the calendar did not say which version this is; nothing was done"); }
    let e = rest_if(http, token, if body.is_some() { M::PATCH } else { M::DELETE }, &format!("{base}{path}"), &quiet(), body, version).await?;
    Ok(if method == "calendar_update" { json!({"ok": true, "event": event_row(kind, &e)}) } else { json!({"ok": true, "deleted": event_row(kind, &old)}) })
}

/// Who the account belongs to, shown to the human after sign-in.
pub async fn whoami(http: &reqwest::Client, kind: &str, token: &Auth<'_>) -> anyhow::Result<String> {
    let v = if kind == "gmail" { rest(http, token, reqwest::Method::GET, &format!("{GMAIL}/profile"), &[], None).await?["emailAddress"].clone() }
    // the main calendar's id is the account's address
    else if kind == "google_calendar" { rest(http, token, reqwest::Method::GET, GCAL, &[], None).await?["id"].clone() } else {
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
    #[test] fn times_are_understood() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(when("2026-12-03T14:00:00-05:00").unwrap(), (when("2026-12-03T19:00Z").unwrap().0, false));
        assert_eq!(iso(when("2026-12-03T19:00:30.5Z").unwrap().0), "2026-12-03T19:00:30Z");
        assert_eq!(crate::events::hhmm(when("2026-12-03T14:05").unwrap().0 as f64), "14:05"); // local
        assert_eq!(when("2026-12-03").unwrap(), (when("2026-12-03T00:00").unwrap().0, true));
        for bad in ["", "tomorrow", "2026-02-30", "2026-13-01", "2026-12-03T25:00", "2026-12-03T14:00\r\nX"] { assert!(when(bad).is_err(), "{bad:?}"); }
    }
    #[test] fn event_bodies() {
        let p = json!({"title": "T", "start": "2026-12-03T14:00Z", "end": "2026-12-03T15:00Z", "location": "L", "notes": "N"});
        assert_eq!(event_body("gmail", &p, true).unwrap(), json!({"summary": "T", "location": "L", "description": "N", "start": {"dateTime": "2026-12-03T14:00:00Z"}, "end": {"dateTime": "2026-12-03T15:00:00Z"}}));
        assert_eq!(event_body("outlook", &p, true).unwrap(), json!({"subject": "T", "location": {"displayName": "L"}, "body": {"contentType": "text", "content": "N"}, "isAllDay": false,
            "start": {"dateTime": "2026-12-03T14:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2026-12-03T15:00:00", "timeZone": "UTC"}}));
        let day = json!({"title": "T", "start": "2026-12-03", "end": "2026-12-04"});
        assert_eq!(event_body("gmail", &day, true).unwrap()["start"], json!({"date": "2026-12-03"}));
        assert_eq!(event_body("gmail", &day, false).unwrap()["start"], json!({"date": "2026-12-03", "dateTime": null}));
        assert_eq!(event_body("outlook", &day, true).unwrap()["isAllDay"], true);
        assert_eq!(event_body("gmail", &json!({"id": "x", "notes": ""}), false).unwrap(), json!({"description": ""}));
        for (bad, new) in [(json!({"title": "T", "start": "2026-12-03", "end": "2026-12-03"}), true), (json!({"title": "T", "start": "2026-12-03", "end": "2026-12-04T10:00"}), true),
                           (json!({"start": "2026-12-03", "end": "2026-12-04"}), true), (json!({"start": "2026-12-03"}), false), (json!({"id": "x"}), false)] { assert!(event_body("gmail", &bad, new).is_err(), "{bad}"); }
    }
    /// A fake calendar service: (method, path and query, body) of every request. Event "shared" has an attendee, "locked" answers 403.
    async fn fake_calendar() -> (String, std::sync::Arc<std::sync::Mutex<Vec<(String, String, String)>>>) {
        let (l, log) = (tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(), std::sync::Arc::new(std::sync::Mutex::new(vec![])));
        let (base, l2) = (format!("http://{}", l.local_addr().unwrap()), log.clone());
        let app = axum::Router::new().fallback(move |m: axum::http::Method, u: axum::http::Uri, h: axum::http::HeaderMap, b: String| async move {
            l2.lock().unwrap().push((m.to_string(), u.to_string(), b));
            if m == "PATCH" || m == "DELETE" {
                assert_eq!(h["if-match"], "\"v1\"");
                // someone added a guest after the check
                if u.path().ends_with("raced") { return (axum::http::StatusCode::PRECONDITION_FAILED, axum::Json(json!({}))); }
            }
            let ev = |who: Value| json!({"id": "e1", "etag": "\"v1\"", "@odata.etag": "\"v1\"", "summary": "Old", "subject": "Old", "start": {"dateTime": "2026-12-03T14:00:00"}, "end": {"dateTime": "2026-12-03T15:00:00"}, "attendees": who});
            let (code, v) = if u.path().ends_with("locked") { (403, json!({"error": {"message": "Request had insufficient authentication scopes."}})) }
                else if u.path().ends_with("shared") { (200, ev(json!([{"email": "a@x.io"}]))) }
                else if m == "GET" && !u.path().contains("/events/") { (200, json!({"items": [ev(Value::Null)], "value": [ev(json!([]))]})) }
                else { (200, ev(json!([]))) };
            (axum::http::StatusCode::from_u16(code).unwrap(), axum::Json(v))
        });
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (base, log)
    }
    #[tokio::test] async fn calendar_changes_never_reach_other_people() {
        let ((base, log), http) = (fake_calendar().await, reqwest::Client::new());
        for kind in ["gmail", "outlook"] {
            let call = |m: &'static str, p: Value| { let (http, base) = (http.clone(), base.clone()); async move { calendar(&http, &base, kind, &Auth::Bearer("t"), m, &p).await } };
            let l = call("calendar_list", json!({"from": "2026-12-03", "to": "2026-12-03"})).await.unwrap();
            assert_eq!((&l["events"][0]["title"], &l["events"][0]["attendees"], &l["more"]), (&json!("Old"), &json!(0), &json!(false)));
            let new = json!({"title": "T", "start": "2026-12-03T14:00Z", "end": "2026-12-03T15:00Z"});
            call("calendar_add", new.clone()).await.unwrap();
            call("calendar_update", json!({"id": "e1", "title": "New"})).await.unwrap();
            call("calendar_delete", json!({"id": "e1"})).await.unwrap();
            let seen: Vec<_> = log.lock().unwrap().drain(..).collect();
            let of = |m: &str| seen.iter().find(|x| x.0 == m).unwrap().clone();
            assert!(!seen.iter().any(|x| x.2.contains("attendees")));
            for m in ["POST", "PATCH", "DELETE"] { assert_eq!(of(m).1.contains("sendUpdates=none"), kind == "gmail", "{m}"); }
            assert!(of("PATCH").2.contains("New") && !of("PATCH").2.contains("start"));
            // inviting, and changing an event with other people in it, is refused before anything is sent
            let mut inv = new;
            inv["attendees"] = json!(["a@x.io"]);
            assert!(call("calendar_add", inv).await.unwrap_err().to_string().contains("Nobody can be invited"));
            for m in ["calendar_update", "calendar_delete"] {
                let p = if m == "calendar_update" { json!({"id": "shared", "title": "x"}) } else { json!({"id": "shared"}) };
                assert!(call(m, p).await.unwrap_err().to_string().contains("other attendees"));
            }
            assert!(log.lock().unwrap().drain(..).all(|x| x.0 == "GET"));
            assert!(call("calendar_delete", json!({"id": "raced"})).await.unwrap_err().to_string().contains("nothing was done"));
            log.lock().unwrap().clear();
            // a sign-in without the calendar scope
            assert_eq!(call("calendar_delete", json!({"id": "locked"})).await.unwrap_err().to_string(), NO_CALENDAR);
            log.lock().unwrap().clear();
        }
    }
    #[test] fn calendar_scopes() {
        assert!(has_calendar("gmail", "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/calendar.events"));
        assert!(!has_calendar("gmail", "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/calendar.events.readonly"));
        assert!(has_calendar("outlook", "User.Read https://graph.microsoft.com/Calendars.ReadWrite") && !has_calendar("outlook", "User.Read Mail.ReadWrite"));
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
