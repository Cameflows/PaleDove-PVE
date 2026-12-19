use std::collections::HashMap;

use crate::db_params;
use crate::i18n::t_for;
use crate::services::mailer::{
    button, esc_lines, is_mail_configured, mail_locale, p, render_mail, send_mail, RenderMailOpts,
};
use crate::state::AppState;

/// 只通知启用公告邮件且已验证邮箱的有效账号；每次读取一批，避免遗漏用户。
pub async fn email_announcement(state: &AppState, title: &str, content: &str, base_url: &str) {
    if !is_mail_configured(&state.settings.mail().await) {
        return;
    }
    let site = state.settings.site().await;
    let mut rendered: HashMap<String, String> = HashMap::new();
    let mut after: i32 = 0;
    let preheader: String = content.chars().take(120).collect();
    let subject = format!("【{}】{title}", site.site_name);
    let trimmed_base = base_url.trim_end_matches('/');

    loop {
        let Ok(users) = state
            .db
            .query_all(
                r#"SELECT "id", "email", "locale", "role" FROM "User"
                   WHERE "id" > $1 AND "status" = 'ACTIVE' AND "announceEmail" = true AND "emailVerifiedAt" IS NOT NULL
                   ORDER BY "id" ASC LIMIT 200"#,
                db_params![after],
            )
            .await
        else {
            return;
        };
        if users.is_empty() {
            return;
        }
        for row in &users {
            let email = row.str("email");
            let role = row.str("role");
            let locale = mail_locale(row.opt_str("locale").as_deref());
            let key = format!("{}:{role}", locale.as_str());
            if !rendered.contains_key(&key) {
                let path = if role == "ADMIN" {
                    "/admin"
                } else {
                    "/console/dashboard"
                };
                let url = format!("{trimmed_base}{path}");
                let body = format!(
                    "{}{}",
                    p(&esc_lines(content)),
                    button(&url, &t_for(locale, "announcement.view"), locale)
                );
                let footer = t_for(locale, "announcement.mailFooter");
                let html = render_mail(
                    state,
                    RenderMailOpts {
                        title,
                        body: &body,
                        preheader: Some(&preheader),
                        footer: Some(&footer),
                        locale: Some(locale.as_str()),
                        badge: None,
                        base_url: Some(base_url),
                    },
                )
                .await;
                rendered.insert(key.clone(), html);
            }
            if let Some(html) = rendered.get(&key) {
                if let Err(e) = send_mail(state, &email, &subject, html, None).await {
                    tracing::error!("announcement email failed for {email}: {}", e.message);
                }
            }
            after = row.i32("id");
        }
    }
}
