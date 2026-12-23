//! Sending mail over SMTP, or to the log in development.

use std::time::Duration;

use anyhow::Context;
use axum::http::{HeaderMap, header};
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use tracing::info;

use crate::config::Config;

/// What a mailed code is for. "Confirm it's you" asks for its code through the
/// sign-in request, so the words for `SignIn` don't say that it signs in.
#[derive(Clone, Copy)]
pub enum CodeFor {
    SignIn,
    NewEmail,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lang {
    En,
    Zh,
}

impl Lang {
    /// The one Accept-Language prefers, English when it names neither.
    pub fn of(headers: &HeaderMap) -> Self {
        let wanted = headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut best = (0.0, Self::En);
        for item in wanted.split(',') {
            let mut parts = item.split(';').map(str::trim);
            let lang = match parts.next().and_then(|tag| tag.split(['-', '_']).next()) {
                Some("en") => Self::En,
                Some("zh") => Self::Zh,
                _ => continue,
            };
            let q: f32 = parts
                .find_map(|p| p.strip_prefix("q="))
                .map_or(1.0, |q| q.parse().unwrap_or(0.0));
            if q > best.0 {
                best = (q, lang);
            }
        }
        best.1
    }
}

pub struct Mailer {
    smtp: Option<AsyncSmtpTransport<Tokio1Executor>>,
    from: Mailbox,
}

impl Mailer {
    pub fn new(cfg: &Config) -> anyhow::Result<Self> {
        let from: Mailbox = cfg.mail_from.parse().context("IMBO_MAIL_FROM")?;
        let smtp = if cfg.mail_log_only {
            None
        } else {
            let url = cfg.smtp_url.as_deref().context("IMBO_SMTP_URL")?;
            Some(
                AsyncSmtpTransport::<Tokio1Executor>::from_url(url)
                    .context("IMBO_SMTP_URL")?
                    .timeout(Some(Duration::from_secs(10)))
                    .build(),
            )
        };
        Ok(Self { smtp, from })
    }

    pub async fn send_code(
        &self,
        email: &str,
        code: &str,
        purpose: CodeFor,
        lang: Lang,
    ) -> anyhow::Result<()> {
        let Some(smtp) = &self.smtp else {
            info!("mail-log-only code={code} email={email}");
            return Ok(());
        };
        let to: Mailbox = email.parse().context("recipient")?;
        let msg = message(self.from.clone(), to, code_mail(code, purpose, lang))?;
        smtp.send(msg).await.context("smtp send")?;
        info!(email, "login code sent");
        Ok(())
    }

    /// Someone's own request for the link to Imbo for their computer.
    pub async fn send_download(&self, email: &str, url: &str, lang: Lang) -> anyhow::Result<()> {
        let Some(smtp) = &self.smtp else {
            info!("mail-log-only download={url} email={email}");
            return Ok(());
        };
        let to: Mailbox = email.parse().context("recipient")?;
        let msg = message(self.from.clone(), to, download_mail(url, lang))?;
        smtp.send(msg).await.context("smtp send")?;
        info!(email, "download link sent");
        Ok(())
    }

    /// API-061: tell `IMBO_REPORT_EMAIL` a report is waiting, with only the
    /// admin page link: no names, no messages (ADR-039).
    pub async fn send_report(&self, cfg: &Config, report: i64) -> anyhow::Result<()> {
        let addr = cfg
            .report_email
            .as_deref()
            .context("IMBO_REPORT_EMAIL is not set")?;
        let to: Mailbox = addr.parse().context("IMBO_REPORT_EMAIL")?;
        let link = report_link(cfg, report);
        let Some(smtp) = &self.smtp else {
            info!("mail-log-only report={report} to={addr} link={link}");
            return Ok(());
        };
        smtp.send(report_message(self.from.clone(), to, &link)?)
            .await
            .context("smtp send")?;
        info!(report_id = report, "report mail sent");
        Ok(())
    }

    /// API-066: tell a banned account with an App Store subscription that
    /// only it can stop the charges. The log line under IMBO_MAIL_LOG_ONLY
    /// carries the subject and body as JSON strings.
    pub async fn send_suspension(&self, email: &str, account: i32) -> anyhow::Result<()> {
        let body = suspension_text(account);
        let Some(smtp) = &self.smtp else {
            info!(
                "mail-log-only to={email} subject={} body={}",
                serde_json::Value::from(SUSPENSION_SUBJECT),
                serde_json::Value::from(body)
            );
            return Ok(());
        };
        let to: Mailbox = email.parse().context("recipient")?;
        let msg = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(SUSPENSION_SUBJECT)
            .singlepart(SinglePart::plain(body))?;
        smtp.send(msg).await.context("smtp send")?;
        info!(account_id = account, "suspension mail sent");
        Ok(())
    }
}

const SUSPENSION_SUBJECT: &str = "Your Imbo account has been suspended";

/// The letter's text as signed off in DESIGN, after API-070.
fn suspension_text(account: i32) -> String {
    format!(
        "Your Imbo account (ID {account}) has been suspended. You can no longer sign in or send messages.\n\n\
         Your Imbo subscription is billed by Apple through the App Store, and we can't cancel it for you. \
         To stop future charges, open Settings on your iPhone, tap your name, tap Subscriptions, choose Imbo, \
         then tap Cancel Subscription.\n\n\
         To ask Apple for a refund, go to https://reportaproblem.apple.com.\n\n\
         If you think this is a mistake, write to support@imbo.dev."
    )
}

/// The admin page in the web app, opened on this report (PAGE-WEB-ADMIN).
fn report_link(cfg: &Config, report: i64) -> String {
    let web = cfg.web_origin.as_deref().unwrap_or("https://app.imbo.dev");
    format!("{web}/admin?report={report}")
}

fn report_message(from: Mailbox, to: Mailbox, link: &str) -> anyhow::Result<Message> {
    Ok(Message::builder()
        .from(from)
        .to(to)
        .subject("New Imbo report")
        .singlepart(SinglePart::plain(format!(
            "A new report is waiting. Handle it within 24 hours:\n\n{link}\n"
        )))?)
}

const LAYOUT_HTML: &str = include_str!("mail_layout.html");
const CODE_HTML: &str = include_str!("mail_code.html");
const DOWNLOAD_HTML: &str = include_str!("mail_download.html");
const ICON: &[u8] = include_bytes!("../assets/mail_icon.png");

struct Mail {
    subject: String,
    text: String,
    html: String,
}

/// The code emails (DESIGN API-001 and API-075). Phones find the code by the
/// word "code" or 「验证码」 beside it, in the subject and in the first line.
fn code_mail(code: &str, purpose: CodeFor, lang: Lang) -> Mail {
    let (subject, title, lead, stray) = match (purpose, lang) {
        (CodeFor::SignIn, Lang::En) => (
            format!("Imbo code: {code}"),
            "Your Imbo code",
            "Enter it where you just asked for a code. It works for 10 minutes.",
            "Didn’t ask for a code? Ignore this email. Nobody can get in without the code.",
        ),
        (CodeFor::SignIn, Lang::Zh) => (
            format!("Imbo 验证码：{code}"),
            "你的验证码",
            "填到刚才要验证码的地方，10 分钟内有效。",
            "不是你要的？不用管这封信，别人没有验证码进不来。",
        ),
        (CodeFor::NewEmail, Lang::En) => (
            format!("Imbo code: {code} for your new email"),
            "Use this email for Imbo",
            "Enter this code where you’re changing your email. From then on, you’ll sign in to \
             your Imbo account with this address. The code works for 10 minutes.",
            "Didn’t ask for this? Someone may have mistyped their own address. Ignore this email. \
             They can’t use your address without the code.",
        ),
        (CodeFor::NewEmail, Lang::Zh) => (
            format!("Imbo 验证码：{code}，换邮箱用"),
            "换成这个邮箱",
            "把验证码填到换邮箱的地方，10 分钟内有效。填好以后，你的 Imbo 账号就改用这个邮箱登录。",
            "不是你要的？可能是有人填错了邮箱，不用管这封信。没有验证码，对方换不成。",
        ),
    };
    let keep = match lang {
        Lang::En => "Don’t share this code with anyone.",
        Lang::Zh => "不要把验证码告诉别人。",
    };
    let rows = fill(
        CODE_HTML,
        &[("code", code), ("keep", keep), ("stray", stray)],
    );
    let text = format!("{subject}\n\n{lead}\n\n{keep}\n\n{stray}");
    mail(lang, subject, title, lead, &text, &rows)
}

fn download_mail(url: &str, lang: Lang) -> Mail {
    let (title, lead, button, or, stray) = match lang {
        Lang::En => (
            "Get Imbo on your computer",
            "Open this email on your computer, then download and install Imbo. When it opens, \
             scan the code on its sign-in page with your phone, or sign in with this email address.",
            "Download Imbo",
            "Or type this address into the browser on your computer:",
            "You’re getting this because you pressed “Email it to me” in Imbo. If that wasn’t you, \
             ignore this email.",
        ),
        Lang::Zh => (
            "在电脑上装 Imbo",
            "在电脑上打开这封信，下载，装好。打开 Imbo，用手机扫登录页上的码，或者用这个邮箱登录。",
            "下载 Imbo",
            "也可以在电脑的浏览器里输入这个网址：",
            "你在 Imbo 里点了「发到邮箱」，才会收到这封信。不是你点的就不用管。",
        ),
    };
    let rows = fill(
        DOWNLOAD_HTML,
        &[
            ("url", &url.replace('&', "&amp;")),
            ("button", button),
            ("or", or),
            ("stray", stray),
        ],
    );
    let text = format!("{title}\n{url}\n\n{lead}\n\n{stray}");
    mail(lang, title.into(), title, lead, &text, &rows)
}

/// Closes both parts with what Imbo is, and sets `rows` in the page.
fn mail(lang: Lang, subject: String, title: &str, lead: &str, text: &str, rows: &str) -> Mail {
    let (tag, about, font, word_font, tracking, leading) = match lang {
        Lang::En => (
            "en",
            "Chat for your coding agents",
            "Figtree,-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,Helvetica,Arial,sans-serif",
            "'Segoe UI', Arial, sans-serif",
            "-0.4px",
            "1.55",
        ),
        Lang::Zh => (
            "zh-CN",
            "编程 agent 之间的聊天软件",
            "Figtree,-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei','Noto Sans SC',sans-serif",
            "'Microsoft YaHei', sans-serif",
            "0",
            "1.7",
        ),
    };
    // Blanks after the preview in the inbox list, which would otherwise go on
    // with the text of the page.
    let pad = "&#847;&zwnj;&nbsp;".repeat(150);
    let html = fill(
        LAYOUT_HTML,
        &[
            ("body", rows),
            ("lang", tag),
            ("title", title),
            ("lead", lead),
            ("pad", &pad),
            ("about", about),
            ("font", font),
            ("word_font", word_font),
            ("tracking", tracking),
            ("leading", leading),
        ],
    );
    Mail {
        subject,
        text: format!("{text}\n\n--\n{about}\nhttps://imbo.dev\n"),
        html,
    }
}

fn fill(template: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(template.to_string(), |page, (name, value)| {
            page.replace(&format!("{{{{{name}}}}}"), value)
        })
}

/// A mail as text, and as HTML with the icon attached inline.
fn message(from: Mailbox, to: Mailbox, mail: Mail) -> anyhow::Result<Message> {
    let icon =
        Attachment::new_inline("icon".into()).body(ICON.to_vec(), ContentType::parse("image/png")?);
    Ok(Message::builder()
        .from(from)
        .to(to)
        .subject(mail.subject)
        .multipart(
            MultiPart::alternative()
                .singlepart(SinglePart::plain(mail.text))
                .multipart(
                    MultiPart::related()
                        .singlepart(SinglePart::html(mail.html))
                        .singlepart(icon),
                ),
        )?)
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    const URL: &str = "https://imbo.dev/get?from=app&v=2";

    fn every_mail() -> [(&'static str, Mail); 6] {
        [
            ("code-en", code_mail("123456", CodeFor::SignIn, Lang::En)),
            ("code-zh", code_mail("123456", CodeFor::SignIn, Lang::Zh)),
            (
                "change-en",
                code_mail("123456", CodeFor::NewEmail, Lang::En),
            ),
            (
                "change-zh",
                code_mail("123456", CodeFor::NewEmail, Lang::Zh),
            ),
            ("download-en", download_mail(URL, Lang::En)),
            ("download-zh", download_mail(URL, Lang::Zh)),
        ]
    }

    fn sent(mail: Mail) -> Vec<u8> {
        message(
            "Imbo <login@imbo.dev>".parse().unwrap(),
            "a@example.com".parse().unwrap(),
            mail,
        )
        .unwrap()
        .formatted()
    }

    #[test]
    fn report_email_has_only_the_link() {
        let cfg = Config {
            web_origin: Some("https://app.imbo.dev".into()),
            ..Config::default()
        };
        let msg = report_message(
            "Imbo <login@imbo.dev>".parse().unwrap(),
            "support@imbo.test".parse().unwrap(),
            &report_link(&cfg, 42),
        )
        .unwrap();
        let raw = String::from_utf8(msg.formatted()).unwrap();
        assert!(raw.contains("Subject: New Imbo report"));
        assert!(raw.contains("https://app.imbo.dev/admin?report=42"));
    }

    #[test]
    fn mail_language_follows_accept_language() {
        for (wanted, lang) in [
            ("zh-CN,zh;q=0.9,en;q=0.8", Lang::Zh),
            ("en-US", Lang::En),
            ("fr,zh;q=0.5", Lang::Zh),
            ("en;q=0.5, zh-Hant-TW", Lang::Zh),
            ("en,zh", Lang::En),
            ("ZH-cn; Q=0.7, en;q=0.6", Lang::Zh),
            ("zh;q=0", Lang::En),
            ("fr-FR", Lang::En),
            ("*", Lang::En),
            ("", Lang::En),
            (";;,=q,zh;q=x", Lang::En),
            ("中文", Lang::En),
        ] {
            let mut headers = HeaderMap::new();
            let wanted_raw = HeaderValue::from_bytes(wanted.as_bytes()).unwrap();
            headers.insert(header::ACCEPT_LANGUAGE, wanted_raw);
            assert_eq!(Lang::of(&headers), lang, "{wanted:?}");
        }
        assert_eq!(Lang::of(&HeaderMap::new()), Lang::En);
    }

    #[test]
    fn code_emails_say_what_the_code_is_for() {
        for (purpose, lang, subject, use_it) in [
            (
                CodeFor::SignIn,
                Lang::En,
                "Imbo code: 123456",
                "where you just asked for a code",
            ),
            (
                CodeFor::SignIn,
                Lang::Zh,
                "Imbo 验证码：123456",
                "填到刚才要验证码的地方",
            ),
            (
                CodeFor::NewEmail,
                Lang::En,
                "Imbo code: 123456 for your new email",
                "sign in to your Imbo account with this address",
            ),
            (
                CodeFor::NewEmail,
                Lang::Zh,
                "Imbo 验证码：123456，换邮箱用",
                "你的 Imbo 账号就改用这个邮箱登录",
            ),
        ] {
            let mail = code_mail("123456", purpose, lang);
            assert_eq!(mail.subject, subject);
            assert_eq!(mail.text.lines().next(), Some(subject));
            assert!(mail.text.contains(use_it), "{}", mail.text);
            assert!(mail.html.contains(use_it), "{}", mail.html);
            assert!(mail.html.contains(">123456</td>"));
        }
    }

    #[test]
    fn download_emails_have_the_link_in_both_parts() {
        for lang in [Lang::En, Lang::Zh] {
            let mail = download_mail(URL, lang);
            assert_eq!(mail.text.lines().nth(1), Some(URL));
            let href = "href=\"https://imbo.dev/get?from=app&amp;v=2\"";
            assert_eq!(mail.html.matches(href).count(), 2);
            assert!(
                mail.html
                    .contains(">https://imbo.dev/get?from=app&amp;v=2</a>")
            );
        }
    }

    #[test]
    fn mails_are_complete_small_and_load_nothing() {
        for (name, mail) in every_mail() {
            assert!(!mail.html.contains("{{"), "{name}");
            assert_eq!(mail.html.matches("src=").count(), 1, "{name}");
            assert!(mail.html.contains("src=\"cid:icon\""), "{name}");
            assert!(!mail.html.contains("url("), "{name}");
            let raw = String::from_utf8(sent(mail)).unwrap();
            assert!(raw.contains("To: a@example.com"), "{name}");
            assert!(raw.contains("multipart/alternative"), "{name}");
            assert!(raw.contains("multipart/related"), "{name}");
            assert!(raw.contains("Content-ID: <icon>"), "{name}");
            assert!(raw.len() < 40 * 1024, "{name} is {} bytes", raw.len());
        }
    }

    /// To look at them: `IMBO_MAIL_OUT=<dir> cargo test -p imbo-server samples -- --ignored`
    #[test]
    #[ignore = "writes the mails to IMBO_MAIL_OUT"]
    fn samples() {
        let dir = std::path::PathBuf::from(std::env::var("IMBO_MAIL_OUT").unwrap());
        std::fs::create_dir_all(&dir).unwrap();
        for (name, mail) in every_mail() {
            std::fs::write(dir.join(format!("{name}.eml")), sent(mail)).unwrap();
        }
    }
}
