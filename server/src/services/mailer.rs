use std::time::Duration;

use chrono::Utc;
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use regex::Regex;
use std::sync::OnceLock;

use crate::crypto::{random_token, sha256_hex};
use crate::db_params;
use crate::error::AppError;
use crate::i18n::{current_locale, t_for, t_vars_for, Locale};
use crate::services::models::UserRow;
use crate::settings::MailSettings;
use crate::state::{AppState, CapturedMail};

const C_INK: &str = "#111111";
const C_TEXT: &str = "#334155";
const C_MUTED: &str = "#64748b";
const C_FAINT: &str = "#94a3b8";
const C_LINE: &str = "#e5e8ef";
const C_PAGE: &str = "#f6f7f9";
const C_SOFT: &str = "#f8fafc";
const FONT: &str = "-apple-system,BlinkMacSystemFont,'Segoe UI','PingFang SC','Hiragino Sans GB','Microsoft YaHei',Helvetica,Arial,sans-serif";

pub fn mail_locale(locale: Option<&str>) -> Locale {
    locale.and_then(Locale::normalize).unwrap_or(Locale::ZhCn)
}

pub fn is_mail_configured(mail: &MailSettings) -> bool {
    mail.enabled && !mail.host.is_empty() && !mail.from_email.is_empty()
}

pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn esc_lines(s: &str) -> String {
    esc(s).replace("\r\n", "<br>").replace('\n', "<br>")
}

pub fn p(html: &str) -> String {
    format!(r#"<p style="margin:0 0 14px;font-size:14px;line-height:1.75;color:{C_TEXT}">{html}</p>"#)
}

pub fn muted(html: &str) -> String {
    format!(r#"<p style="margin:18px 0 0;font-size:12px;line-height:1.7;color:{C_FAINT}">{html}</p>"#)
}

pub fn quote(html: &str) -> String {
    format!(r#"<div style="margin:4px 0 6px;padding:14px 16px;background:{C_SOFT};border:1px solid {C_LINE};border-left:3px solid {C_INK};border-radius:8px;font-size:14px;line-height:1.75;color:{C_TEXT}">{html}</div>"#)
}

pub fn button(url: &str, text: &str, l: Locale) -> String {
    let fallback = match l {
        Locale::ZhCn => "如果按钮无法点击，请复制下面的链接到浏览器打开：",
        Locale::ZhTw => "如果按鈕無法點擊，請複製下面的連結到瀏覽器開啟：",
        Locale::En => "If the button does not work, copy this link into your browser:",
    };
    let eu = esc(url);
    let et = esc(text);
    format!(
        r#"<table role="presentation" cellpadding="0" cellspacing="0" border="0" style="margin:22px 0 6px"><tr>
<td style="border-radius:8px;background:{C_INK}"><a href="{eu}" target="_blank" style="display:inline-block;padding:11px 22px;font-family:{FONT};font-size:14px;font-weight:600;line-height:1;color:#ffffff;text-decoration:none;border-radius:8px">{et}</a></td>
</tr></table>
<p style="margin:14px 0 0;font-size:12px;line-height:1.6;color:{C_FAINT}">{fallback}<br><a href="{eu}" target="_blank" style="color:{C_MUTED};word-break:break-all">{eu}</a></p>"#
    )
}

pub fn tag(text: &str, tone: &str) -> String {
    let (bg, fg) = match tone {
        "amber" => ("#fffbeb", "#b45309"),
        "red" => ("#fef2f2", "#b91c1c"),
        _ => ("#f1f5f9", "#475569"),
    };
    format!(
        r#"<span style="display:inline-block;padding:2px 8px;border-radius:999px;background:{bg};color:{fg};font-size:12px;font-weight:600;line-height:1.6">{}</span>"#,
        esc(text)
    )
}

pub struct RenderMailOpts<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub preheader: Option<&'a str>,
    pub footer: Option<&'a str>,
    pub locale: Option<&'a str>,
    pub badge: Option<&'a str>,
    pub base_url: Option<&'a str>,
}

async fn logo_url(state: &AppState, base_url: &str) -> Option<String> {
    if base_url.is_empty() {
        return None;
    }
    let icon = state.settings.site_icon().await;
    if !icon.data.is_empty() {
        if icon.mime == "image/svg+xml" {
            return None;
        }
        let ts = chrono::DateTime::parse_from_rfc3339(&icon.updated_at)
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        return Some(format!("{base_url}/api/site/icon?v={ts}"));
    }
    Some(format!("{base_url}/logo.png"))
}

pub async fn render_mail(state: &AppState, opts: RenderMailOpts<'_>) -> String {
    let l = mail_locale(opts.locale);
    let site = state.settings.site().await;
    let name = esc(&site.site_name);
    let base_url = opts
        .base_url
        .or(state.config.panel_url.as_deref())
        .unwrap_or("")
        .trim_end_matches('/');
    let logo = logo_url(state, base_url).await;
    let host = base_url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let default_footer = match l {
        Locale::ZhCn => "此邮件由系统自动发送，请勿直接回复。",
        Locale::ZhTw => "此郵件由系統自動發送，請勿直接回覆。",
        Locale::En => "This email was sent automatically. Please do not reply.",
    };
    let footer = opts.footer.unwrap_or(default_footer);
    let logo_td = logo
        .map(|u| {
            format!(
                r#"<td style="padding-right:10px;vertical-align:middle"><img src="{}" width="28" height="28" alt="" style="display:block;width:28px;height:28px;border:0;border-radius:6px"></td>"#,
                esc(&u)
            )
        })
        .unwrap_or_default();
    let badge_div = opts
        .badge
        .map(|b| format!(r#"<div style="margin:0 0 12px">{b}</div>"#))
        .unwrap_or_default();
    let footer_link = if !base_url.is_empty() {
        format!(
            r#"<a href="{}" target="_blank" style="color:{C_MUTED};text-decoration:none">{name} · {}</a>"#,
            esc(base_url),
            esc(host)
        )
    } else {
        name.clone()
    };
    format!(
        r#"<!doctype html>
<html lang="{}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="light only">
<meta name="supported-color-schemes" content="light">
<title>{}</title>
</head>
<body style="margin:0;padding:0;background:{C_PAGE};-webkit-text-size-adjust:100%">
<div style="display:none;max-height:0;overflow:hidden;opacity:0;color:transparent">{}&#8203;</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:{C_PAGE}"><tr><td align="center" style="padding:32px 16px">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:560px;font-family:{FONT}">
  <tr><td style="padding:0 4px 18px">
    <table role="presentation" cellpadding="0" cellspacing="0" border="0"><tr>
      {logo_td}
      <td style="vertical-align:middle;font-size:16px;font-weight:600;color:{C_INK};letter-spacing:-0.01em">{name}</td>
    </tr></table>
  </td></tr>
  <tr><td style="background:#ffffff;border:1px solid {C_LINE};border-radius:12px;padding:32px 32px 28px">
    {badge_div}
    <h1 style="margin:0 0 18px;font-size:20px;line-height:1.4;font-weight:600;color:{C_INK};letter-spacing:-0.01em">{}</h1>
    {}
  </td></tr>
  <tr><td style="padding:20px 4px 0;font-size:12px;line-height:1.7;color:{C_FAINT}">
    {footer}<br>
    {footer_link}
  </td></tr>
</table>
</td></tr></table>
</body>
</html>"#,
        l.as_str(),
        esc(opts.title),
        esc(opts.preheader.unwrap_or("")),
        esc(opts.title),
        opts.body,
    )
}

pub fn html_to_text(html: &str) -> String {
    static RE_HEAD: OnceLock<Regex> = OnceLock::new();
    static RE_STYLE: OnceLock<Regex> = OnceLock::new();
    static RE_TITLE: OnceLock<Regex> = OnceLock::new();
    static RE_PRE: OnceLock<Regex> = OnceLock::new();
    static RE_LINK: OnceLock<Regex> = OnceLock::new();
    static RE_BR: OnceLock<Regex> = OnceLock::new();
    static RE_BLOCK: OnceLock<Regex> = OnceLock::new();
    static RE_TD: OnceLock<Regex> = OnceLock::new();
    static RE_TAG: OnceLock<Regex> = OnceLock::new();
    static RE_NL: OnceLock<Regex> = OnceLock::new();

    let s = RE_HEAD
        .get_or_init(|| Regex::new(r"(?is)<head\b[^>]*>.*?</head>").unwrap())
        .replace_all(html, "");
    let s = RE_STYLE
        .get_or_init(|| Regex::new(r"(?is)<style\b[^>]*>.*?</style>").unwrap())
        .replace_all(&s, "");
    let s = RE_TITLE
        .get_or_init(|| Regex::new(r"(?is)<title\b[^>]*>.*?</title>").unwrap())
        .replace_all(&s, "");
    let s = RE_PRE
        .get_or_init(|| Regex::new(r#"(?is)<div\s+style="display:none[^"]*"[^>]*>.*?</div>"#).unwrap())
        .replace_all(&s, "");
    let tag_re = RE_TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());
    let s = RE_LINK
        .get_or_init(|| Regex::new(r#"(?is)<a [^>]*href="([^"]+)"[^>]*>(.*?)</a>"#).unwrap())
        .replace_all(&s, |caps: &regex::Captures| {
            let href = &caps[1];
            let txt = tag_re.replace_all(&caps[2], "").trim().to_string();
            if !txt.is_empty() && txt != href {
                format!("{txt}（{href}）")
            } else {
                href.to_string()
            }
        });
    let s = RE_BR
        .get_or_init(|| Regex::new(r"(?i)<br\s*/?>").unwrap())
        .replace_all(&s, "\n");
    let s = RE_BLOCK
        .get_or_init(|| Regex::new(r"(?i)</(p|div|h1|tr|table)>").unwrap())
        .replace_all(&s, "\n");
    let s = RE_TD
        .get_or_init(|| Regex::new(r"(?i)</td>").unwrap())
        .replace_all(&s, "  ");
    let s = tag_re.replace_all(&s, "");
    let s = s
        .replace("&nbsp;", " ")
        .replace("&#8203;", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let joined = s
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");
    RE_NL
        .get_or_init(|| Regex::new(r"\n{3,}").unwrap())
        .replace_all(&joined, "\n\n")
        .trim()
        .to_string()
}

fn build_smtp_transport(
    state: &AppState,
    mail: &MailSettings,
) -> Result<AsyncSmtpTransport<Tokio1Executor>, AppError> {
    let mut builder = if mail.secure {
        let tls = TlsParameters::new(mail.host.clone())
            .map_err(|e| AppError::bad_request(format!("SMTP TLS error: {e}")))?;
        AsyncSmtpTransport::<Tokio1Executor>::relay(&mail.host)
            .map_err(|e| AppError::bad_request(format!("SMTP relay error: {e}")))?
            .tls(Tls::Wrapper(tls))
    } else {
        let tls = TlsParameters::new(mail.host.clone())
            .map_err(|e| AppError::bad_request(format!("SMTP TLS error: {e}")))?;
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&mail.host)
            .tls(Tls::Opportunistic(tls))
    };
    builder = builder
        .port(mail.port)
        .timeout(Some(Duration::from_secs(20)));
    if !mail.user.is_empty() {
        let pass = if mail.password_enc.is_empty() {
            String::new()
        } else {
            state
                .crypto
                .decrypt(&mail.password_enc)
                .map_err(|e| AppError::bad_request(format!("SMTP password decrypt error: {e}")))?
        };
        builder = builder.credentials(Credentials::new(mail.user.clone(), pass));
    }
    Ok(builder.build())
}

pub async fn verify_mail_connection(state: &AppState, mail: &MailSettings) -> Result<(), AppError> {
    if state.mail_capture.lock().ok().and_then(|g| g.clone()).is_some() {
        return Ok(());
    }
    let transport = build_smtp_transport(state, mail)?;
    let ok = transport
        .test_connection()
        .await
        .map_err(|e| AppError::bad_request(format!("SMTP connection failed: {e}")))?;
    if !ok {
        return Err(AppError::bad_request("SMTP connection verification failed"));
    }
    Ok(())
}

pub async fn send_mail(
    state: &AppState,
    to: &str,
    subject: &str,
    html: &str,
    override_cfg: Option<&MailSettings>,
) -> Result<bool, AppError> {
    let text = html_to_text(html);
    if let Some(cb) = state.mail_capture.lock().ok().and_then(|g| g.clone()) {
        cb(CapturedMail {
            to: to.to_string(),
            subject: subject.to_string(),
            html: html.to_string(),
            text,
        });
        return Ok(true);
    }
    let mail = match override_cfg {
        Some(m) => m.clone(),
        None => state.settings.mail().await,
    };
    if !is_mail_configured(&mail) {
        return Ok(false);
    }
    let site = state.settings.site().await;
    let from_name = if mail.from_name.is_empty() {
        site.site_name
    } else {
        mail.from_name.clone()
    };
    let from_addr: lettre::Address = mail
        .from_email
        .parse()
        .map_err(|e| AppError::bad_request(format!("invalid from email: {e}")))?;
    let to_addr: lettre::Address = to
        .parse()
        .map_err(|e| AppError::bad_request(format!("invalid to email: {e}")))?;
    let email = Message::builder()
        .from(Mailbox::new(Some(from_name), from_addr))
        .to(Mailbox::new(None, to_addr))
        .subject(subject)
        .multipart(
            MultiPart::alternative()
                .singlepart(SinglePart::plain(text))
                .singlepart(SinglePart::html(html.to_string())),
        )
        .map_err(|e| AppError::internal(format!("mail build error: {e}")))?;
    let transport = build_smtp_transport(state, &mail)?;
    transport
        .send(email)
        .await
        .map_err(|e| AppError::bad_request(format!("SMTP send error: {e}")))?;
    Ok(true)
}

pub async fn send_test_email(
    state: &AppState,
    to: &str,
    mail: &MailSettings,
    base_url: &str,
    locale: Option<&str>,
) -> Result<bool, AppError> {
    let site = state.settings.site().await;
    let l = mail_locale(locale.or(Some(current_locale().as_str())));
    let title = t_for(l, "mail.testTitle");
    let body_txt = t_for(l, "mail.testBody");
    let body_html = p(&esc(&body_txt));
    let html = render_mail(
        state,
        RenderMailOpts {
            title: &title,
            body: &body_html,
            preheader: Some(&body_txt),
            footer: None,
            locale: Some(l.as_str()),
            badge: None,
            base_url: Some(base_url),
        },
    )
    .await;
    send_mail(
        state,
        to,
        &t_vars_for(l, "mail.testSubject", &[("site", &site.site_name)]),
        &html,
        Some(mail),
    )
    .await
}

pub async fn send_reset_email(
    state: &AppState,
    user: &UserRow,
    token: &str,
    base_url: &str,
) -> Result<bool, AppError> {
    let l = mail_locale(user.locale.as_deref().or(Some(current_locale().as_str())));
    let site = state.settings.site().await;
    let link = format!(
        "{}/reset-password#token={}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(token)
    );
    let title = t_for(l, "mail.resetTitle");
    let display = user.name.as_deref().unwrap_or(&user.username);
    let body_text = t_for(l, "mail.resetBody");
    let body = format!(
        "{}{}{}{}",
        p(&esc(&t_vars_for(l, "mail.hello", &[("name", display)]))),
        p(&esc(&body_text)),
        button(&link, &t_for(l, "mail.resetButton"), l),
        muted(&esc(&t_for(l, "mail.resetIgnore")))
    );
    let html = render_mail(
        state,
        RenderMailOpts {
            title: &title,
            body: &body,
            preheader: Some(&body_text),
            footer: None,
            locale: Some(l.as_str()),
            badge: None,
            base_url: Some(base_url),
        },
    )
    .await;
    send_mail(
        state,
        &user.email,
        &t_vars_for(l, "mail.resetSubject", &[("site", &site.site_name)]),
        &html,
        None,
    )
    .await
}

pub async fn send_ticket_email(
    state: &AppState,
    to_email: &str,
    user_locale: Option<&str>,
    ticket_id: i32,
    ticket_subject: &str,
    content: &str,
    for_admin: bool,
    base_url: &str,
) -> Result<bool, AppError> {
    let l = mail_locale(user_locale);
    let site = state.settings.site().await;
    let excerpt = if content.chars().count() > 500 {
        format!("{}…", content.chars().take(500).collect::<String>())
    } else {
        content.to_string()
    };
    let num_str = (ticket_id + 10000).to_string();
    let title = t_vars_for(
        l,
        "mail.ticketTitle",
        &[("id", &num_str), ("title", ticket_subject)],
    );
    let url = format!(
        "{}/{}/{}",
        base_url.trim_end_matches('/'),
        if for_admin { "admin/tickets" } else { "console/tickets" },
        ticket_id
    );
    let intro = t_for(
        l,
        if for_admin {
            "mail.ticketUserMessage"
        } else {
            "mail.ticketReply"
        },
    );
    let body = format!(
        r#"{}<blockquote style="margin:18px 0;padding:14px 18px;background:#f8fafc;border-left:3px solid #e5e8ef;font-size:14px;line-height:1.8">{}</blockquote>{}"#,
        p(&esc(&intro)),
        esc_lines(&excerpt),
        button(&url, &t_for(l, "mail.ticketButton"), l)
    );
    let pre: String = excerpt.chars().take(120).collect();
    let html = render_mail(
        state,
        RenderMailOpts {
            title: &title,
            body: &body,
            preheader: Some(&pre),
            footer: None,
            locale: Some(l.as_str()),
            badge: None,
            base_url: Some(base_url),
        },
    )
    .await;
    send_mail(state, to_email, &format!("【{}】{title}", site.site_name), &html, None).await
}

pub async fn send_verification(
    state: &AppState,
    user: &UserRow,
    base_url: &str,
) -> Result<bool, AppError> {
    let token = random_token(32);
    let now = Utc::now();
    let expires = now + chrono::Duration::hours(24);
    let mut tx = state.db.begin().await?;
    tx.execute(
        r#"UPDATE "EmailVerificationToken" SET "usedAt" = $1 WHERE "userId" = $2 AND "usedAt" IS NULL"#,
        db_params![now, user.id],
    )
    .await?;
    tx.execute(
        r#"INSERT INTO "EmailVerificationToken" ("userId", "tokenHash", "expiresAt", "createdAt") VALUES ($1, $2, $3, $4)"#,
        db_params![user.id, sha256_hex(token.as_bytes()), expires, now],
    )
    .await?;
    tx.commit().await?;

    let site = state.settings.site().await;
    let url = format!(
        "{}/verify-email#token={}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(&token)
    );
    let l = mail_locale(user.locale.as_deref().or(Some(current_locale().as_str())));
    let display = user.name.as_deref().unwrap_or(&user.username);
    let body = format!(
        "{}{}{}{}",
        p(&esc(&t_vars_for(l, "mail.hello", &[("name", display)]))),
        p(&esc(&t_vars_for(
            l,
            "mail.verifyIntro",
            &[("site", &site.site_name)]
        ))),
        button(&url, &t_for(l, "mail.verifyButton"), l),
        muted(&esc(&t_for(l, "mail.verifyIgnore")))
    );
    let title = t_for(l, "mail.verifyTitle");
    let pre = t_for(l, "mail.verifyPreheader");
    let html = render_mail(
        state,
        RenderMailOpts {
            title: &title,
            body: &body,
            preheader: Some(&pre),
            footer: None,
            locale: Some(l.as_str()),
            badge: None,
            base_url: Some(base_url),
        },
    )
    .await;
    send_mail(
        state,
        &user.email,
        &t_vars_for(l, "mail.verifySubject", &[("site", &site.site_name)]),
        &html,
        None,
    )
    .await
}

pub async fn verify_email_token(state: &AppState, token: &str) -> Result<(), AppError> {
    let mut tx = state.db.begin().await?;
    let hash = sha256_hex(token.as_bytes());
    let now = Utc::now();
    let row = tx
        .query_opt(
            r#"SELECT "id", "userId", "usedAt", "expiresAt" FROM "EmailVerificationToken" WHERE "tokenHash" = $1"#,
            db_params![hash],
        )
        .await?;
    let Some(r) = row else {
        return Err(AppError::bad_request(t_for(
            current_locale(),
            "auth.verifyExpired",
        )));
    };
    if r.opt_datetime("usedAt").is_some() || r.datetime("expiresAt") <= now {
        return Err(AppError::bad_request(t_for(
            current_locale(),
            "auth.verifyExpired",
        )));
    }
    let used = tx
        .execute(
            r#"UPDATE "EmailVerificationToken" SET "usedAt" = $1 WHERE "id" = $2 AND "usedAt" IS NULL AND "expiresAt" > $3"#,
            db_params![now, r.i32("id"), now],
        )
        .await?;
    if used == 0 {
        return Err(AppError::bad_request(t_for(
            current_locale(),
            "auth.verifyExpired",
        )));
    }
    tx.execute(
        r#"UPDATE "User" SET "emailVerifiedAt" = $1, "updatedAt" = $2 WHERE "id" = $3"#,
        db_params![now, now, r.i32("userId")],
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

// ───────── Business / Queued Mail ─────────

const QUEUE_KEY: &str = "mail:queue";
const MAX_ATTEMPTS: i32 = 3;

#[derive(serde::Serialize, serde::Deserialize)]
struct QueuedMail {
    to: String,
    subject: String,
    html: String,
    attempts: i32,
}

pub async fn send_business_notice(
    state: &AppState,
    user_id: i32,
    event: &str,
    vars: &[(&str, &str)],
    dedupe: &str,
    ttl_secs: u64,
) -> Result<bool, AppError> {
    let Some(user) = crate::services::models::find_user_by_id(&state.db, user_id).await? else {
        return Ok(false);
    };
    let pref = if event == "lowBalance" {
        user.balance_alert
    } else {
        user.alert_email
    };
    if user.role != "USER"
        || user.status != "ACTIVE"
        || user.email_verified_at.is_none()
        || !pref
        || !is_mail_configured(&state.settings.mail().await)
    {
        return Ok(false);
    }
    let key = format!("mail-notice:{user_id}:{event}:{dedupe}");
    if !state.kv.set_nx_ex(&key, "1", ttl_secs).await.unwrap_or(false) {
        return Ok(false);
    }
    let res = async {
        let site = state.settings.site().await;
        let l = mail_locale(user.locale.as_deref());
        let title = t_for(l, &format!("mail.{event}Title"));
        let text = t_vars_for(l, &format!("mail.{event}Body"), vars);
        let base_url = state.config.panel_url.as_deref().unwrap_or("");
        let display = user.name.as_deref().unwrap_or(&user.username);
        let btn = if !base_url.is_empty() {
            button(
                &format!("{}/console/billing", base_url.trim_end_matches('/')),
                &t_for(l, "mail.billingButton"),
                l,
            )
        } else {
            String::new()
        };
        let body = format!(
            "{}{}{}",
            p(&esc(&t_vars_for(l, "mail.hello", &[("name", display)]))),
            p(&esc(&text)),
            btn
        );
        let footer = t_for(l, "mail.businessOff");
        let html = render_mail(
            state,
            RenderMailOpts {
                title: &title,
                body: &body,
                preheader: Some(&text),
                footer: Some(&footer),
                locale: Some(l.as_str()),
                badge: None,
                base_url: Some(base_url),
            },
        )
        .await;
        send_mail(state, &user.email, &format!("【{}】{title}", site.site_name), &html, None).await
    }
    .await;

    match res {
        Ok(true) => Ok(true),
        Ok(false) => {
            let _ = state.kv.del(&key).await;
            Ok(false)
        }
        Err(e) => {
            let _ = state.kv.del(&key).await;
            Err(e)
        }
    }
}

pub async fn render_notice_mail(
    state: &AppState,
    user: &UserRow,
    title: &str,
    content: &str,
    related: &str,
) -> (String, String) {
    let site = state.settings.site().await;
    let l = mail_locale(user.locale.as_deref());
    let base_url = state.config.panel_url.as_deref().unwrap_or("");
    let display = user.name.as_deref().unwrap_or(&user.username);
    let btn = if !base_url.is_empty() {
        button(
            &format!("{}/console/notifications", base_url.trim_end_matches('/')),
            &t_for(l, "mail.noticeButton"),
            l,
        )
    } else {
        String::new()
    };
    let body = format!(
        "{}{}{}{}",
        p(&esc(&t_vars_for(l, "mail.hello", &[("name", display)]))),
        p(&esc_lines(content)),
        muted(&esc(related)),
        btn
    );
    let pre: String = content.chars().take(120).collect();
    let html = render_mail(
        state,
        RenderMailOpts {
            title,
            body: &body,
            preheader: Some(&pre),
            footer: None,
            locale: Some(l.as_str()),
            badge: None,
            base_url: Some(base_url),
        },
    )
    .await;
    (format!("【{}】{title}", site.site_name), html)
}

pub async fn queue_mail(state: &AppState, to: &str, subject: &str, html: &str) {
    let item = QueuedMail {
        to: to.to_string(),
        subject: subject.to_string(),
        html: html.to_string(),
        attempts: 0,
    };
    if let Ok(json) = serde_json::to_string(&item) {
        let _ = state.kv.rpush(QUEUE_KEY, &json).await;
    }
}

pub async fn mail_queue_length(state: &AppState) -> usize {
    state.kv.llen(QUEUE_KEY).await.unwrap_or(0)
}

pub async fn send_queued_mail(state: &AppState) {
    let Some(raw) = state.kv.lpop(QUEUE_KEY).await.ok().flatten() else {
        return;
    };
    let Ok(mut mail) = serde_json::from_str::<QueuedMail>(&raw) else {
        return;
    };
    match send_mail(state, &mail.to, &mail.subject, &mail.html, None).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!("queued mail to {} skipped: mail is not configured", mail.to);
        }
        Err(e) => {
            mail.attempts += 1;
            if mail.attempts < MAX_ATTEMPTS {
                if let Ok(json) = serde_json::to_string(&mail) {
                    let _ = state.kv.rpush(QUEUE_KEY, &json).await;
                }
            }
            tracing::warn!(
                "queued mail to {} failed (attempt {}): {}",
                mail.to,
                mail.attempts,
                e.message
            );
        }
    }
}
