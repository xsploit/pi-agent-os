//! IMAP mailbox access and SMTP submission over verified TLS.

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use imap::types::{Flag, NameAttribute};
use lettre::{
    message::{header::ContentType, Mailbox},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use mail_parser::{MessageParser, MimeHeaders};
use rustls::{pki_types::ServerName, ClientConfig, RootCertStore, StreamOwned};
use serde_json::{json, Value};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Account {
    pub email: String,
    pub imap_host: String,
    pub imap_port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub password: String,
}

pub fn preset(email: &str) -> Option<(&'static str, u16, &'static str, u16)> {
    let (local, domain) = email.rsplit_once('@')?;
    if local.is_empty() || local.contains('@') {
        return None;
    }
    match domain.to_ascii_lowercase().as_str() {
        "gmail.com" | "googlemail.com" => Some(("imap.gmail.com", 993, "smtp.gmail.com", 465)),
        "icloud.com" | "me.com" | "mac.com" => {
            Some(("imap.mail.me.com", 993, "smtp.mail.me.com", 587))
        }
        _ => None,
    }
}

const TIMEOUT: Duration = Duration::from_secs(30);
const BODY_LIMIT: usize = 40_000;

fn single_line(s: &str) -> Result<&str> {
    ensure!(!s.contains(['\r', '\n', '\0']), "invalid control character");
    Ok(s)
}

fn quoted(s: &str) -> Result<String> {
    Ok(format!(
        "\"{}\"",
        single_line(s)?.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[derive(Debug, PartialEq)]
struct Id {
    folder: String,
    validity: u32,
    uid: u32,
}

impl Id {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&(&self.folder, self.validity, self.uid)).unwrap())
    }

    fn decode(encoded: &str) -> Result<Self> {
        let invalid = |_| anyhow!("invalid message id");
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(invalid)?;
        let (folder, validity, uid): (String, u32, u32) =
            serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid message id"))?;
        single_line(&folder)?;
        ensure!(
            !folder.is_empty() && validity > 0 && uid > 0,
            "invalid message id"
        );
        Ok(Self {
            folder,
            validity,
            uid,
        })
    }
}

fn required<'a>(p: &'a Value, name: &str) -> Result<&'a str> {
    p[name]
        .as_str()
        .with_context(|| format!("{name} must be a string"))
}

fn optional<'a>(p: &'a Value, name: &str) -> Result<Option<&'a str>> {
    if p[name].is_null() {
        return Ok(None);
    }
    required(p, name).map(Some)
}

fn flag(p: &Value, name: &str, default: bool) -> Result<bool> {
    if p[name].is_null() {
        return Ok(default);
    }
    p[name]
        .as_bool()
        .with_context(|| format!("{name} must be a boolean"))
}

// Bound the entire IMAP operation, including a response split across many reads.
struct DeadlineSocket(TcpStream, Instant);

impl DeadlineSocket {
    fn remaining(&self) -> io::Result<Duration> {
        self.1
            .checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "IMAP deadline"))
    }
}

impl Read for DeadlineSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(Some(self.remaining()?))?;
        self.0.read(buf)
    }
}

impl Write for DeadlineSocket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.set_write_timeout(Some(self.remaining()?))?;
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

type Imap = imap::Session<StreamOwned<rustls::ClientConnection, DeadlineSocket>>;

fn imap_tls(roots: RootCertStore) -> Arc<ClientConfig> {
    Arc::new(
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("ring supports TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

async fn imap_call<T: Send + 'static>(
    a: &Account,
    tls: Arc<ClientConfig>,
    work: impl FnOnce(&mut Imap) -> Result<T> + Send + 'static,
) -> Result<T> {
    single_line(&a.email)?;
    single_line(&a.password)?;
    single_line(&a.imap_host)?;
    let deadline = Instant::now() + TIMEOUT;
    let name =
        ServerName::try_from(a.imap_host.clone()).map_err(|_| anyhow!("invalid IMAP host"))?;
    let addresses = tokio::time::timeout(
        TIMEOUT,
        tokio::net::lookup_host((&*a.imap_host, a.imap_port)),
    )
    .await
    .context("IMAP lookup timed out")?
    .context("IMAP lookup failed")?
    .collect::<Vec<_>>();
    let a = a.clone();
    tokio::task::spawn_blocking(move || {
        let tcp = connect(&addresses, deadline)?;
        let tls = rustls::ClientConnection::new(tls, name).context("IMAP TLS setup failed")?;
        let mut client = imap::Client::new(StreamOwned::new(tls, DeadlineSocket(tcp, deadline)));
        let greeting = client
            .read_greeting()
            .map_err(|_| anyhow!("IMAP TLS or greeting failed"))?;
        ensure!(
            greeting.starts_with(b"* OK "),
            "IMAP server refused connection"
        );
        let mut session = client
            .login(a.email, a.password)
            .map_err(|_| anyhow!("IMAP login failed"))?;
        work(&mut session)
    })
    .await?
}

fn connect(addresses: &[SocketAddr], deadline: Instant) -> Result<TcpStream> {
    for address in addresses {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if let Ok(tcp) = TcpStream::connect_timeout(address, left) {
            return Ok(tcp);
        }
    }
    bail!("IMAP connection failed")
}

// Servers can echo credentials in arbitrary response text. Drop protocol errors at the boundary.
fn checked<T>(result: imap::error::Result<T>, operation: &str) -> Result<T> {
    result.map_err(|_| anyhow!("IMAP {operation} failed"))
}

fn mailbox(imap: &mut Imap, folder: &str, writable: bool) -> Result<imap::types::Mailbox> {
    single_line(folder)?;
    if writable {
        checked(imap.select(folder), "select")
    } else {
        checked(imap.examine(folder), "examine")
    }
}

fn select_id(imap: &mut Imap, id: &Id, writable: bool) -> Result<()> {
    ensure!(
        mailbox(imap, &id.folder, writable)?.uid_validity == Some(id.validity),
        "stale message id (UIDVALIDITY changed)"
    );
    Ok(())
}

fn special(imap: &mut Imap, flags: &[&str]) -> Result<String> {
    let folders = checked(
        imap.list(Some(""), Some("\"*\" RETURN (SPECIAL-USE)")),
        "list",
    )
    .or_else(|_| checked(imap.list(Some(""), Some("\"*\"")), "list"))?;
    for flag in flags {
        if let Some(folder) = folders.iter().find(|folder| folder.attributes().iter().any(
            |attribute| matches!(attribute, NameAttribute::Custom(value) if value.eq_ignore_ascii_case(flag))
        )) {
            return Ok(single_line(folder.name())?.to_owned());
        }
    }
    bail!("server did not advertise the required special-use folder")
}

fn addresses(header: Option<&mail_parser::Address<'_>>) -> Vec<Value> {
    header
        .into_iter()
        .flat_map(|header| header.iter())
        .map(|entry| {
            json!({
                "name": entry.name, "email": entry.address
            })
        })
        .collect()
}

fn metadata(message: &mail_parser::Message<'_>, id: &Id, read: bool) -> Value {
    json!({
        "id": id.encode(), "folder": id.folder, "read": read,
        "subject": message.subject().unwrap_or_default(),
        "from": addresses(message.from()), "to": addresses(message.to()),
        "cc": addresses(message.cc()), "date": message.date().map(|date| date.to_rfc3339()),
        "message_id": message.message_id()
    })
}

fn list(imap: &mut Imap, folder: &str, criteria: &str, limit: usize, oldest: bool) -> Result<Value> {
    let validity = mailbox(imap, folder, false)?
        .uid_validity
        .context("missing UIDVALIDITY")?;
    if limit == 0 {
        return Ok(json!({"messages": []}));
    }
    let mut uids: Vec<_> = checked(imap.uid_search(criteria), "search")?
        .into_iter()
        .collect();
    uids.sort_unstable_by(|a, b| if oldest { a.cmp(b) } else { b.cmp(a) });
    uids.truncate(limit);
    if uids.is_empty() {
        return Ok(json!({"messages": []}));
    }
    let set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let fetches = checked(
        imap.uid_fetch(set, "(UID FLAGS BODY.PEEK[HEADER])"),
        "fetch",
    )?;
    let mut messages = Vec::new();
    for uid in uids {
        if let Some(fetch) = fetches.iter().find(|fetch| fetch.uid == Some(uid)) {
            if let Some(message) = fetch
                .header()
                .and_then(|bytes| MessageParser::default().parse(bytes))
            {
                let id = Id {
                    folder: folder.into(),
                    validity,
                    uid,
                };
                messages.push(metadata(&message, &id, fetch.flags().contains(&Flag::Seen)));
            }
        }
    }
    Ok(json!({"messages": messages}))
}

fn html_text(html: &str) -> Result<String> {
    html2text::config::plain()
        .string_from_read(html.as_bytes(), 100)
        .map_err(|_| anyhow!("HTML conversion failed"))
}

fn message_body(message: &mail_parser::Message<'_>) -> Result<String> {
    let text = if let Some(plain) = message.text_bodies().find_map(|part| {
        if let mail_parser::PartType::Text(text) = &part.body {
            Some(text.as_ref())
        } else {
            None
        }
    }) {
        plain.to_owned()
    } else if let Some(html) = message.body_html(0) {
        html_text(&html)?
    } else {
        String::new()
    };
    Ok(text.chars().take(BODY_LIMIT).collect())
}

fn with_message<T>(
    imap: &mut Imap,
    id: &Id,
    query: &str,
    work: impl FnOnce(mail_parser::Message<'_>, bool) -> Result<T>,
) -> Result<T> {
    select_id(imap, id, false)?;
    let fetched = checked(imap.uid_fetch(id.uid.to_string(), query), "fetch")?;
    let fetch = fetched
        .iter()
        .find(|fetch| fetch.uid == Some(id.uid))
        .context("message not found")?;
    let message = MessageParser::default()
        .parse(
            fetch
                .body()
                .or_else(|| fetch.header())
                .context("missing message data")?,
        )
        .context("invalid message data")?;
    work(message, fetch.flags().contains(&Flag::Seen))
}

fn message_id(s: &str) -> Result<String> {
    let s = single_line(s)?.trim();
    let bare = s
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(s);
    ensure!(
        !bare.is_empty()
            && !bare
                .contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>')),
        "invalid reply message ID"
    );
    Ok(format!("<{bare}>"))
}

struct Reply {
    parent: String,
    references: String,
}

fn reply(message: &mail_parser::Message<'_>) -> Result<Reply> {
    let parent = message_id(
        message
            .message_id()
            .context("original message has no Message-ID")?,
    )?;
    let mut references = Vec::new();
    let ids = message.references();
    if let Some(values) = ids.as_text_list() {
        for value in values {
            references.push(message_id(value)?);
        }
    } else if let Some(value) = ids.as_text().or_else(|| message.in_reply_to().as_text()) {
        references.push(message_id(value)?);
    }
    references.push(parent.clone());
    Ok(Reply {
        parent,
        references: references.join(" "),
    })
}

fn parse_mailbox(value: &str) -> Result<Mailbox> {
    single_line(value)?;
    value.parse().map_err(|_| anyhow!("invalid mail address"))
}

fn build_message(a: &Account, p: &Value, reply: Option<Reply>, send: bool) -> Result<Message> {
    let mut builder = Message::builder()
        .from(parse_mailbox(&a.email)?)
        .subject(single_line(optional(p, "subject")?.unwrap_or(""))?)
        .header(ContentType::TEXT_PLAIN);
    let mut count = 0;
    for field in ["to", "cc", "bcc"] {
        let mut recipients = Vec::new();
        match &p[field] {
            Value::Null => {}
            Value::String(value) => {
                single_line(value)?;
                // Lettre handles quoted display names and comma-separated address lists.
                let parsed: lettre::message::Mailboxes = value
                    .parse()
                    .map_err(|_| anyhow!("invalid recipient list"))?;
                recipients.extend(parsed);
            }
            Value::Array(values) => {
                for value in values {
                    recipients.push(parse_mailbox(
                        value.as_str().context("recipient must be a string")?,
                    )?);
                }
            }
            _ => bail!("{field} must be a string or array"),
        }
        for recipient in recipients {
            count += 1;
            builder = match field {
                "to" => builder.to(recipient),
                "cc" => builder.cc(recipient),
                _ => builder.bcc(recipient),
            };
        }
    }
    // Lettre requires an envelope even for a draft with no recipients.
    if !send {
        let from = parse_mailbox(&a.email)?.email;
        builder = builder.envelope(lettre::address::Envelope::new(
            Some(from.clone()),
            vec![from],
        )?);
    } else {
        ensure!(count > 0, "at least one recipient is required");
    }
    if let Some(reply) = reply {
        builder = builder
            .in_reply_to(reply.parent)
            .references(reply.references);
    }
    builder
        .message_id(None)
        .body(optional(p, "body")?.unwrap_or_default().to_owned())
        .map_err(|_| anyhow!("could not build message"))
}

async fn submit(
    a: &Account,
    message: Message,
    tls: TlsParameters,
    starttls: bool,
) -> Result<Value> {
    single_line(&a.email)?;
    single_line(&a.password)?;
    let tls = if starttls {
        Tls::Required(tls)
    } else {
        Tls::Wrapper(tls)
    };
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&a.smtp_host)
        .port(a.smtp_port)
        .tls(tls)
        .timeout(Some(TIMEOUT))
        .credentials(Credentials::new(a.email.clone(), a.password.clone()))
        .build();
    match tokio::time::timeout(TIMEOUT, transport.send(message)).await {
        Ok(Ok(_)) => Ok(json!({"sent": true})),
        Ok(Err(error)) if error.is_tls() => bail!("SMTP TLS negotiation failed"),
        Ok(Err(error)) if error.is_permanent() || error.is_transient() => {
            bail!("SMTP server rejected submission")
        }
        _ => bail!("SMTP submission failed and the delivery outcome is unknown"),
    }
}

pub async fn call(a: &Account, method: &str, p: &Value) -> Result<Value> {
    let tls = imap_tls(RootCertStore::from_iter(
        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
    ));
    dispatch(a, method, p, tls, None).await
}

async fn dispatch(
    a: &Account,
    method: &str,
    p: &Value,
    tls: Arc<ClientConfig>,
    smtp_override: Option<(TlsParameters, bool)>,
) -> Result<Value> {
    match method {
        "draft" | "send" => {
            let send = method == "send";
            // Validate caller-supplied headers before making any connection.
            let mut message = build_message(a, p, None, send)?;
            if let Some(id) = optional(p, "reply_to_id")? {
                let id = Id::decode(id)?;
                let headers = imap_call(a, tls.clone(), move |imap| {
                    with_message(imap, &id, "(UID BODY.PEEK[HEADER])", |message, _| {
                        reply(&message)
                    })
                })
                .await?;
                message = build_message(a, p, Some(headers), send)?;
            }
            if send {
                let (smtp_tls, starttls) = match smtp_override {
                    Some(config) => config,
                    None => {
                        single_line(&a.smtp_host)?;
                        ensure!(
                            matches!(a.smtp_port, 465 | 587),
                            "SMTP requires port 465 or 587"
                        );
                        let tls = TlsParameters::new(a.smtp_host.clone())
                            .map_err(|_| anyhow!("SMTP TLS setup failed"))?;
                        (tls, a.smtp_port == 587)
                    }
                };
                submit(a, message, smtp_tls, starttls).await
            } else {
                imap_call(a, tls, move |imap| {
                    let folder = special(imap, &["\\Drafts"])?;
                    let escaped = quoted(&folder)?;
                    // imap 2.4 adds the outer quotes but does not escape the mailbox.
                    let escaped = &escaped[1..escaped.len() - 1];
                    checked(
                        imap.append_with_flags(escaped, message.formatted(), &[Flag::Draft]),
                        "append draft",
                    )?;
                    Ok(json!({"drafted": true, "folder": folder}))
                })
                .await
            }
        }
        "check" => {
            imap_call(a, tls, |imap| {
                let inbox = mailbox(imap, "INBOX", false)?;
                let unread = checked(imap.uid_search("UNSEEN"), "search")?.len();
                Ok(json!({"folder": "INBOX", "messages": inbox.exists, "unread": unread}))
            })
            .await
        }
        "folders" => {
            imap_call(a, tls, |imap| {
                let folders = checked(imap.list(Some(""), Some("\"*\"")), "list")?;
                Ok(json!({"folders": folders.iter().map(|folder| json!({
                "name": folder.name(), "delimiter": folder.delimiter(),
                "selectable": !folder.attributes().contains(&NameAttribute::NoSelect),
                "special_use": folder.attributes().iter().filter_map(|attribute| match attribute {
                    NameAttribute::Custom(flag) => Some(flag.as_ref()),
                    _ => None,
                }).collect::<Vec<_>>()
            })).collect::<Vec<_>>()}))
            })
            .await
        }
        "list" | "search" => {
            let folder = single_line(optional(p, "folder")?.unwrap_or("INBOX"))?.to_owned();
            let limit = if p["limit"].is_null() {
                20
            } else {
                p["limit"]
                    .as_u64()
                    .context("limit must be a nonnegative integer")?
                    .min(50) as usize
            };
            let criteria = if method == "search" {
                let query = required(p, "query")?;
                let charset = if query.is_ascii() {
                    ""
                } else {
                    "CHARSET UTF-8 "
                };
                format!("{charset}TEXT {}", quoted(query)?)
            } else if let Some(uid) = p["after_uid"].as_u64().filter(|n| *n > 0 && *n < u32::MAX as u64) {
                // the inbox watch goes forward from the last message it saw, so none is skipped
                format!("UNSEEN UID {}:*", uid + 1)
            } else if flag(p, "unread", false)? {
                "UNSEEN".into()
            } else {
                "ALL".into()
            };
            let oldest = p["after_uid"].as_u64().unwrap_or(0) > 0;
            imap_call(a, tls, move |imap| list(imap, &folder, &criteria, limit, oldest)).await
        }
        "read" => {
            let id = Id::decode(required(p, "id")?)?;
            imap_call(a, tls, move |imap| with_message(imap, &id, "(UID FLAGS BODY.PEEK[])", |message, read| {
                let mut result = metadata(&message, &id, read);
                result["body"] = json!(message_body(&message)?);
                result["attachments"] = json!(message.attachments().map(|part| {
                    let mime = part.content_type().map(|content| format!("{}/{}", content.ctype(), content.subtype().unwrap_or("octet-stream")));
                    json!({"name": part.attachment_name(), "mime": mime.as_deref().unwrap_or("application/octet-stream"), "size": part.len()})
                }).collect::<Vec<_>>());
                Ok(result)
            })).await
        }
        "mark" | "archive" | "trash" => {
            let id = Id::decode(required(p, "id")?)?;
            let target = match method {
                "archive" => Some(&["\\Archive", "\\All"][..]),
                "trash" => Some(&["\\Trash"][..]),
                _ => None,
            };
            let read = flag(p, "read", true)?;
            imap_call(a, tls, move |imap| {
                select_id(imap, &id, true)?;
                let uid = id.uid.to_string();
                if let Some(flags) = target {
                    let folder = special(imap, flags)?;
                    ensure!(
                        folder != id.folder,
                        "message is already in the destination folder"
                    );
                    checked(imap.uid_mv(uid, &folder), "move")?;
                    Ok(json!({"moved": true, "folder": folder}))
                } else {
                    let action = if read {
                        "+FLAGS.SILENT"
                    } else {
                        "-FLAGS.SILENT"
                    };
                    checked(
                        imap.uid_store(uid, format!("{action} (\\Seen)")),
                        "store flags",
                    )?;
                    Ok(json!({"read": read}))
                }
            })
            .await
        }
        _ => bail!("unknown mail method"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lettre::transport::smtp::client::{Certificate, CertificateStore};
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use tokio::{
        io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };
    use tokio_rustls::TlsAcceptor;

    fn account() -> Account {
        Account {
            email: "tester@example.com".into(),
            password: "test-password".into(),
            imap_host: "127.0.0.1".into(),
            imap_port: 993,
            smtp_host: "127.0.0.1".into(),
            smtp_port: 587,
        }
    }

    #[test]
    fn presets() {
        for domain in ["gmail.com", "googlemail.com", "GMAIL.COM"] {
            assert_eq!(
                preset(&format!("a@{domain}")),
                Some(("imap.gmail.com", 993, "smtp.gmail.com", 465))
            );
        }
        for domain in ["icloud.com", "me.com", "mac.com"] {
            assert_eq!(
                preset(&format!("a@{domain}")),
                Some(("imap.mail.me.com", 993, "smtp.mail.me.com", 587))
            );
        }
        for address in [
            "a@gmail.com.example",
            "a.example",
            "@gmail.com",
            "a@b@gmail.com",
        ] {
            assert_eq!(preset(address), None);
        }
    }

    #[test]
    fn id_round_trip() {
        let id = Id {
            folder: r#"Projects/"a\b""#.into(),
            validity: 73,
            uid: 901,
        };
        assert_eq!(Id::decode(&id.encode()).unwrap(), id);
        assert!(Id::decode(&Id { uid: 0, ..id }.encode()).is_err());
        assert!(Id::decode("invalid!").is_err());
    }

    #[test]
    fn injection_rejected() {
        let a = account();
        for value in ["x\rY", "x\nY", "x\0Y"] {
            assert!(quoted(value).is_err());
            assert!(message_id(value).is_err());
            for key in ["subject", "to", "cc", "bcc"] {
                let mut params = json!({"to": "ok@example.com"});
                params[key] = json!(value);
                assert!(build_message(&a, &params, None, true).is_err());
            }
            let id = Id {
                folder: value.into(),
                validity: 1,
                uid: 1,
            };
            assert!(Id::decode(&id.encode()).is_err());
        }
        assert_eq!(quoted(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
    }

    #[test]
    fn mime_building() {
        let a = account();
        let params = json!({
            "to": "\"Last, First\" <to@example.com>, second@example.com",
            "cc": ["cc@example.com"], "bcc": "hidden@example.com",
            "subject": "Résumé", "body": "Line 1\nLine 2"
        });
        let parent = MessageParser::default().parse(
            b"Message-ID: <parent@example.com>\r\nReferences: <root@example.com> <previous@example.com>\r\n\r\n"
        ).unwrap();
        let message = build_message(&a, &params, Some(reply(&parent).unwrap()), true).unwrap();
        assert_eq!(message.envelope().to().len(), 4);
        let bytes = message.formatted();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("hidden@example.com"));
        let parsed = MessageParser::default().parse(&bytes).unwrap();
        assert_eq!(parsed.subject(), Some("Résumé"));
        assert_eq!(parsed.in_reply_to().as_text(), Some("parent@example.com"));
        assert_eq!(
            parsed.references().as_text_list().unwrap(),
            [
                "root@example.com",
                "previous@example.com",
                "parent@example.com"
            ]
        );
        assert_eq!(
            parsed.body_text(0).unwrap().trim().replace("\r\n", "\n"),
            "Line 1\nLine 2"
        );
        assert!(build_message(
            &a,
            &json!({"body": "Draft without recipients"}),
            None,
            false
        )
        .is_ok());
    }

    #[test]
    fn html_to_text_and_body_cap() {
        let text = html_text("<style>.hidden{color:red}</style><p>Hello &amp; <b>world</b></p><script>bad()</script>").unwrap();
        assert!(text.contains("Hello & world"), "{text}");
        assert!(!text.contains("bad()") && !text.contains("color:red"));
        let raw = format!(
            "Content-Type: text/plain; charset=utf-8\r\n\r\n{}",
            "é".repeat(BODY_LIMIT + 1)
        );
        let message = MessageParser::default().parse(raw.as_bytes()).unwrap();
        assert_eq!(message_body(&message).unwrap().chars().count(), BODY_LIMIT);
    }

    fn server_tls() -> (TlsAcceptor, Arc<ClientConfig>, TlsParameters) {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut options = rcgen::CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        // By default rcgen's validity spans the test environment's clock.
        options.use_authority_key_identifier_extension = true;
        let cert = options.self_signed(&key).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let smtp = TlsParameters::builder("127.0.0.1".into())
            .certificate_store(CertificateStore::None)
            .add_root_certificate(Certificate::from_der(cert.der().to_vec()).unwrap())
            .build_rustls()
            .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
        (TlsAcceptor::from(Arc::new(server)), imap_tls(roots), smtp)
    }

    async fn listener() -> (TcpListener, u16) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    async fn line<S: AsyncRead + Unpin>(stream: &mut BufReader<S>) -> Option<String> {
        let mut line = String::new();
        let n = match stream.read_line(&mut line).await {
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && line.is_empty() => 0,
            Err(error) => panic!("fake server read failed: {error}"),
        };
        (n != 0).then_some(line)
    }

    async fn write<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut BufReader<S>, text: &str) {
        stream.get_mut().write_all(text.as_bytes()).await.unwrap();
        stream.get_mut().flush().await.unwrap();
    }

    const HEADERS: &str = "Subject: example\r\nFrom: sender@example.com\r\nMessage-ID: <id@example.com>\r\nContent-Type: text/plain\r\n\r\n";

    async fn fake_imap(tcp: TcpStream, tls: &TlsAcceptor, expected: &str) {
        let mut tls = BufReader::new(tls.accept(tcp).await.unwrap());
        write(&mut tls, "* OK loopback IMAP\r\n").await;
        let mut seen = Vec::new();
        while let Some(command) = line(&mut tls).await {
            let (tag, command) = command.trim_end().split_once(' ').unwrap();
            seen.push(command.to_owned());
            let response = match command {
                "LOGIN \"tester@example.com\" \"test-password\"" => String::new(),
                "EXAMINE \"INBOX\"" => "* 1 EXISTS\r\n* OK [UIDVALIDITY 73] UIDs valid\r\n".into(),
                "UID SEARCH UNSEEN" => "* SEARCH 901\r\n".into(),
                "UID FETCH 901 (UID FLAGS BODY.PEEK[HEADER])" => {
                    format!(
                        "* 1 FETCH (UID 901 FLAGS () BODY[HEADER] {{{}}}\r\n{HEADERS})\r\n",
                        HEADERS.len()
                    )
                }
                "UID FETCH 901 (UID FLAGS BODY.PEEK[])" => {
                    let bytes = format!("{HEADERS}Hello from IMAP.");
                    format!(
                        "* 1 FETCH (UID 901 FLAGS () BODY[] {{{}}}\r\n{bytes})\r\n",
                        bytes.len()
                    )
                }
                _ => panic!("unexpected IMAP request"),
            };
            write(&mut tls, &format!("{response}{tag} OK completed\r\n")).await;
        }
        assert_eq!(seen.last().unwrap(), expected);
    }

    #[tokio::test]
    async fn tls_imap_list_read_and_stale_id() {
        let mut a = account();
        let (listener, port) = listener().await;
        a.imap_port = port;
        let (server, tls, _) = server_tls();
        let run = tokio::spawn(async move {
            for expected in [
                "UID FETCH 901 (UID FLAGS BODY.PEEK[HEADER])",
                "UID FETCH 901 (UID FLAGS BODY.PEEK[])",
                "EXAMINE \"INBOX\"",
            ] {
                fake_imap(listener.accept().await.unwrap().0, &server, expected).await;
            }
        });
        let listed = dispatch(
            &a,
            "list",
            &json!({"unread": true, "limit": 1}),
            tls.clone(),
            None,
        )
        .await
        .unwrap();
        let item = &listed["messages"][0];
        assert_eq!(item["subject"], "example");
        assert_eq!(item["read"], false);
        let id = item["id"].as_str().unwrap();
        let read = dispatch(&a, "read", &json!({"id": id}), tls.clone(), None)
            .await
            .unwrap();
        assert_eq!(read["body"], "Hello from IMAP.");
        assert_eq!(read["read"], false);
        let stale = Id {
            validity: 74,
            ..Id::decode(id).unwrap()
        }
        .encode();
        let error = dispatch(&a, "read", &json!({"id": stale}), tls, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UIDVALIDITY"));
        run.await.unwrap();
    }

    #[tokio::test]
    async fn imap_refuses_untrusted_certificate() {
        let mut a = account();
        let (listener, port) = listener().await;
        a.imap_port = port;
        let (server, _, _) = server_tls();
        let run = tokio::spawn(async move {
            let tcp = listener.accept().await.unwrap().0;
            assert!(server.accept(tcp).await.is_err());
        });
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let error = dispatch(&a, "list", &json!({}), imap_tls(roots), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("TLS"));
        assert!(!error.to_string().contains(&a.password));
        run.await.unwrap();
    }

    #[tokio::test]
    async fn trash_uses_special_use_and_only_uid_move() {
        let mut a = account();
        let (listener, port) = listener().await;
        a.imap_port = port;
        let (server, tls, _) = server_tls();
        let run = tokio::spawn(async move {
            let tcp = listener.accept().await.unwrap().0;
            let mut stream = BufReader::new(server.accept(tcp).await.unwrap());
            write(&mut stream, "* OK loopback IMAP\r\n").await;
            let commands = [
                ("LOGIN \"tester@example.com\" \"test-password\"", ""),
                (
                    "SELECT \"INBOX\"",
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 73] UIDs valid\r\n",
                ),
                (
                    "LIST \"\" \"*\" RETURN (SPECIAL-USE)",
                    "* LIST (\\Trash) \"/\" \"Deleted Mail\"\r\n",
                ),
                ("UID MOVE 901 \"Deleted Mail\"", "* 1 EXPUNGE\r\n"),
            ];
            for (expected, response) in commands {
                let received = line(&mut stream).await.unwrap();
                let (tag, command) = received.trim_end().split_once(' ').unwrap();
                assert_eq!(command, expected);
                write(&mut stream, &format!("{response}{tag} OK completed\r\n")).await;
            }
            assert!(line(&mut stream).await.is_none());
        });
        let id = Id {
            folder: "INBOX".into(),
            validity: 73,
            uid: 901,
        }
        .encode();
        let result = dispatch(&a, "trash", &json!({"id": id}), tls, None)
            .await
            .unwrap();
        assert_eq!(result, json!({"moved": true, "folder": "Deleted Mail"}));
        run.await.unwrap();
    }

    async fn fake_smtp(tcp: TcpStream, server: &TlsAcceptor, drop_after_data: bool) {
        let mut stream = BufReader::new(tcp);
        write(&mut stream, "220 loopback ESMTP\r\n").await;
        assert!(line(&mut stream).await.unwrap().starts_with("EHLO "));
        write(&mut stream, "250-loopback\r\n250 STARTTLS\r\n").await;
        assert_eq!(line(&mut stream).await.as_deref(), Some("STARTTLS\r\n"));
        write(&mut stream, "220 Begin TLS\r\n").await;
        let mut stream = BufReader::new(server.accept(stream.into_inner()).await.unwrap());
        assert!(line(&mut stream).await.unwrap().starts_with("EHLO "));
        write(&mut stream, "250-loopback\r\n250 AUTH PLAIN\r\n").await;
        let auth = base64::engine::general_purpose::STANDARD
            .encode(b"\0tester@example.com\0test-password");
        assert_eq!(
            line(&mut stream).await.unwrap().trim(),
            format!("AUTH PLAIN {auth}")
        );
        write(&mut stream, "235 Authenticated\r\n").await;
        assert_eq!(
            line(&mut stream).await.as_deref(),
            Some("MAIL FROM:<tester@example.com>\r\n")
        );
        write(&mut stream, "250 Sender OK\r\n").await;
        assert_eq!(
            line(&mut stream).await.as_deref(),
            Some("RCPT TO:<recipient@example.com>\r\n")
        );
        write(&mut stream, "250 Recipient OK\r\n").await;
        assert_eq!(line(&mut stream).await.as_deref(), Some("DATA\r\n"));
        write(&mut stream, "354 Continue\r\n").await;
        let mut data = String::new();
        loop {
            let current = line(&mut stream).await.unwrap();
            if current == ".\r\n" {
                break;
            }
            data.push_str(&current);
        }
        assert!(data.contains("Subject: Test\r\n"));
        assert!(data.contains("\r\n..dot-stuffed\r\n"));
        if !drop_after_data {
            write(&mut stream, "250 Accepted\r\n").await;
            if line(&mut stream).await.as_deref() == Some("QUIT\r\n") {
                write(&mut stream, "221 Bye\r\n").await;
            }
        }
    }

    #[tokio::test]
    async fn starttls_smtp_send_and_ambiguous_outcome() {
        let mut a = account();
        let (listener, port) = listener().await;
        a.smtp_port = port;
        let (server, tls, smtp) = server_tls();
        let run = tokio::spawn(async move {
            for drop_after_data in [false, true] {
                fake_smtp(listener.accept().await.unwrap().0, &server, drop_after_data).await;
            }
        });
        let params = json!({"to": "recipient@example.com", "subject": "Test", "body": "Hello\r\n.dot-stuffed"});
        let result = dispatch(&a, "send", &params, tls.clone(), Some((smtp.clone(), true)))
            .await
            .unwrap();
        assert_eq!(result, json!({"sent": true}));
        let error = dispatch(&a, "send", &params, tls, Some((smtp, true)))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("outcome is unknown"));
        assert!(!error.to_string().contains(&a.password));
        run.await.unwrap();
    }

    #[tokio::test]
    async fn smtp_refuses_missing_starttls() {
        let mut a = account();
        let (listener, port) = listener().await;
        a.smtp_port = port;
        let (_, tls, smtp) = server_tls();
        let run = tokio::spawn(async move {
            let mut stream = BufReader::new(listener.accept().await.unwrap().0);
            write(&mut stream, "220 loopback ESMTP\r\n").await;
            assert!(line(&mut stream).await.unwrap().starts_with("EHLO "));
            write(&mut stream, "250-loopback\r\n250 AUTH PLAIN\r\n").await;
            let next = line(&mut stream).await;
            assert!(matches!(next.as_deref(), None | Some("QUIT\r\n")));
            if next.is_some() {
                write(&mut stream, "221 Bye\r\n").await;
            }
        });
        let params = json!({"to": "recipient@example.com", "body": "Test"});
        let result = dispatch(&a, "send", &params, tls, Some((smtp, true))).await;
        assert!(result.is_err());
        run.await.unwrap();
    }
}
