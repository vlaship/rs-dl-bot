//! Callback handler for the HD upgrade button.

use crate::bot::App;
use crate::downloader::{MediaItem, Quality};
use teloxide::prelude::*;
use teloxide::types::{
    FileId, InlineKeyboardButton, InlineKeyboardMarkup, InputFile, InputMedia, InputMediaVideo,
    MessageId, ParseMode,
};

pub async fn callback_handler(bot: Bot, q: CallbackQuery, app: App) -> ResponseResult<()> {
    let data = match &q.data {
        Some(d) => d.clone(),
        None => return Ok(()),
    };

    if data == "hd:busy" {
        bot.answer_callback_query(q.id)
            .text("Уже качаю HD…")
            .await?;
        return Ok(());
    }

    if data == "force:busy" {
        bot.answer_callback_query(q.id).text("Уже качаю…").await?;
        return Ok(());
    }

    if let Some(short) = data.strip_prefix("force:") {
        return handle_force_callback(bot, q, app, short.to_string()).await;
    }

    if !data.starts_with("hd:") {
        return Ok(());
    }
    let short = data[3..].to_string();

    let Some(msg) = q.message.as_ref().and_then(|m| m.regular_message()) else {
        bot.answer_callback_query(q.id).await?;
        return Ok(());
    };

    let chat_id = msg.chat.id;
    let user_id = q.from.id.0;
    if !app.cfg.is_authorized(chat_id.0, Some(user_id)) {
        bot.answer_callback_query(q.id)
            .text("Нет доступа")
            .show_alert(true)
            .await?;
        return Ok(());
    }

    {
        let mut inflight = app.hd_inflight.lock().await;
        if !inflight.insert(short.clone()) {
            bot.answer_callback_query(q.id)
                .text("Уже качаю HD…")
                .await?;
            return Ok(());
        }
    }

    let row = match app.db.get_callback(&short) {
        Ok(Some(r)) => r,
        _ => {
            app.hd_inflight.lock().await.remove(&short);
            bot.answer_callback_query(q.id)
                .text("Ссылка устарела")
                .show_alert(true)
                .await?;
            return Ok(());
        }
    };
    let normalized_url = row.normalized_url;
    let max_height = row.max_height;

    let _ = bot.answer_callback_query(q.id).await;

    let kb_busy = InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        "⏳ Качаю HD...",
        "hd:busy",
    )]]);
    let _ = bot
        .edit_message_reply_markup(chat_id, msg.id)
        .reply_markup(kb_busy)
        .await;

    // Cache hit for best quality?
    if let Ok(Some(cached)) = app.db.get_cache(&normalized_url, Quality::Best.cache_key()) {
        let fid = serde_json::from_str::<Vec<serde_json::Value>>(&cached.file_ids_json)
            .ok()
            .and_then(|parts| {
                parts.into_iter().find_map(|p| {
                    p.get("id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .or_else(|| p.as_str().map(|s| s.to_string()))
                })
            })
            .or_else(|| {
                serde_json::from_str::<Vec<String>>(&cached.file_ids_json)
                    .ok()
                    .and_then(|ids| ids.into_iter().next())
            });
        if let Some(fid) = fid {
            let cap_text = cached.caption.clone().or_else(|| {
                app.db
                    .get_cache(&normalized_url, Quality::P720.cache_key())
                    .ok()
                    .flatten()
                    .and_then(|c| c.caption)
            });
            let cap = crate::bot::handlers::format_caption(&normalized_url, cap_text.as_deref());
            let media = InputMedia::Video(
                InputMediaVideo::new(InputFile::file_id(FileId(fid)))
                    .caption(cap)
                    .parse_mode(ParseMode::Html),
            );
            match bot.edit_message_media(chat_id, msg.id, media).await {
                Ok(_) => {
                    let _ = bot
                        .edit_message_reply_markup(chat_id, msg.id)
                        .reply_markup(InlineKeyboardMarkup::new(
                            Vec::<Vec<InlineKeyboardButton>>::new(),
                        ))
                        .await;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "cached hd edit failed");
                    restore_button(&bot, chat_id, msg.id, &short, max_height).await;
                }
            }
            app.hd_inflight.lock().await.remove(&short);
            return Ok(());
        }
    }

    let permit = match app.sem.clone().acquire_owned().await {
        Ok(p) => p,
        Err(_) => {
            restore_button(&bot, chat_id, msg.id, &short, max_height).await;
            app.hd_inflight.lock().await.remove(&short);
            return Ok(());
        }
    };

    let parsed = crate::url_parser::ParsedUrl {
        original: normalized_url.clone(),
        normalized: normalized_url.clone(),
        platform: crate::url_parser::extract_media_urls(&normalized_url)
            .into_iter()
            .next()
            .map(|p| p.platform)
            .unwrap_or(crate::url_parser::Platform::Other),
    };

    let tmp = match tempfile::tempdir() {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "tempdir");
            drop(permit);
            restore_button(&bot, chat_id, msg.id, &short, max_height).await;
            app.hd_inflight.lock().await.remove(&short);
            return Ok(());
        }
    };

    let result = app
        .dl
        .download_into_with_options(&parsed, Quality::Best, tmp.path(), true)
        .await;
    drop(permit);

    match result {
        Ok(res) => {
            let video = res.items.into_iter().find_map(|i| match i {
                MediaItem::Video(v) => Some(v),
                _ => None,
            });
            if let Some(v) = video {
                let cap_text = res.caption.clone().or_else(|| {
                    app.db
                        .get_cache(&normalized_url, Quality::P720.cache_key())
                        .ok()
                        .flatten()
                        .and_then(|c| c.caption)
                });
                let cap =
                    crate::bot::handlers::format_caption(&normalized_url, cap_text.as_deref());
                let mut im = InputMediaVideo::new(InputFile::file(&v.path))
                    .supports_streaming(true)
                    .caption(cap)
                    .parse_mode(ParseMode::Html);
                if v.width > 0 && v.height > 0 {
                    im = im
                        .width(v.width.min(u16::MAX as u32) as u16)
                        .height(v.height.min(u16::MAX as u32) as u16);
                }
                if v.duration > 0.0 {
                    im = im.duration(v.duration.round().min(u16::MAX as f64) as u16);
                }
                if let Some(th) = &v.thumbnail {
                    im = im.thumbnail(InputFile::file(th));
                }
                match bot
                    .edit_message_media(chat_id, msg.id, InputMedia::Video(im))
                    .await
                {
                    Ok(edited) => {
                        if let Some(fid) = edited.video().map(|v| v.file.id.to_string()) {
                            let json = serde_json::to_string(&[serde_json::json!({
                                "kind": "video",
                                "id": fid
                            })])
                            .unwrap_or_default();
                            let _ = app.db.put_cache(
                                &normalized_url,
                                Quality::Best.cache_key(),
                                &json,
                                "video",
                                None,
                                cap_text.as_deref(),
                            );
                        }
                        let _ = bot
                            .edit_message_reply_markup(chat_id, msg.id)
                            .reply_markup(InlineKeyboardMarkup::new(
                                Vec::<Vec<InlineKeyboardButton>>::new(),
                            ))
                            .await;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "edit_message_media failed");
                        restore_button(&bot, chat_id, msg.id, &short, max_height).await;
                    }
                }
            } else {
                restore_button(&bot, chat_id, msg.id, &short, max_height).await;
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "hd download failed");
            restore_button(&bot, chat_id, msg.id, &short, max_height).await;
        }
    }

    app.hd_inflight.lock().await.remove(&short);
    Ok(())
}

async fn restore_button(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    short: &str,
    max_height: Option<u32>,
) {
    let label = crate::downloader::hd_button_label(max_height)
        .unwrap_or_else(|| "🎬 1080p+".into());
    let kb = InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        label,
        format!("hd:{short}"),
    )]]);
    let _ = bot
        .edit_message_reply_markup(chat_id, message_id)
        .reply_markup(kb)
        .await;
}

async fn handle_force_callback(
    bot: Bot,
    q: CallbackQuery,
    app: App,
    short: String,
) -> ResponseResult<()> {
    let Some(msg) = q.message.as_ref().and_then(|m| m.regular_message()) else {
        bot.answer_callback_query(q.id).await?;
        return Ok(());
    };

    let chat_id = msg.chat.id;
    let user_id = q.from.id.0;
    if !app.cfg.is_authorized(chat_id.0, Some(user_id)) {
        bot.answer_callback_query(q.id)
            .text("Нет доступа")
            .show_alert(true)
            .await?;
        return Ok(());
    }

    let inflight_key = format!("force:{short}");
    {
        let mut inflight = app.hd_inflight.lock().await;
        if !inflight.insert(inflight_key.clone()) {
            bot.answer_callback_query(q.id).text("Уже качаю…").await?;
            return Ok(());
        }
    }

    let row = match app.db.get_callback(&short) {
        Ok(Some(r)) => r,
        _ => {
            app.hd_inflight.lock().await.remove(&inflight_key);
            bot.answer_callback_query(q.id)
                .text("Ссылка устарела")
                .show_alert(true)
                .await?;
            return Ok(());
        }
    };
    let normalized_url = row.normalized_url;
    let orig_msg_id = MessageId(row.message_id);

    let _ = bot.answer_callback_query(q.id).await;

    let kb_busy = InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        "⏳ Качаю...",
        "force:busy",
    )]]);
    let _ = bot
        .edit_message_reply_markup(chat_id, msg.id)
        .reply_markup(kb_busy)
        .await;

    let permit = match app.sem.clone().acquire_owned().await {
        Ok(p) => p,
        Err(_) => {
            app.hd_inflight.lock().await.remove(&inflight_key);
            return Ok(());
        }
    };

    let parsed = crate::url_parser::parse_media_url(&normalized_url).unwrap_or_else(|| {
        crate::url_parser::ParsedUrl {
            original: normalized_url.clone(),
            normalized: normalized_url.clone(),
            platform: crate::url_parser::Platform::Other,
        }
    });

    tracing::info!(
        source = parsed.platform.as_str(),
        url = %parsed.normalized,
        "force downloading"
    );

    let tmp = match tempfile::tempdir() {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "tempdir");
            drop(permit);
            let _ = bot
                .edit_message_text(chat_id, msg.id, format!("Не удалось скачать: {e}"))
                .reply_markup(InlineKeyboardMarkup::new(
                    Vec::<Vec<InlineKeyboardButton>>::new(),
                ))
                .await;
            app.hd_inflight.lock().await.remove(&inflight_key);
            return Ok(());
        }
    };

    let result = app
        .dl
        .download_into_with_options(&parsed, Quality::P720, tmp.path(), true)
        .await;
    drop(permit);

    match result {
        Ok(res) => {
            match crate::bot::handlers::send_items(
                &bot,
                chat_id,
                orig_msg_id,
                &app,
                &parsed,
                &res.items,
                res.caption.as_deref(),
            )
            .await
            {
                Ok(()) => {
                    tracing::info!(
                        source = parsed.platform.as_str(),
                        url = %parsed.normalized,
                        "download done"
                    );
                    let _ = bot.delete_message(chat_id, msg.id).await;
                    let _ = bot
                        .set_message_reaction(chat_id, orig_msg_id)
                        .reaction(Vec::<teloxide::types::ReactionType>::new())
                        .await;
                }
                Err(e) => {
                    tracing::warn!(
                        source = parsed.platform.as_str(),
                        error = %e,
                        url = %parsed.normalized,
                        "force send failed"
                    );
                    let _ = bot
                        .edit_message_text(chat_id, msg.id, format!("Не удалось отправить: {e}"))
                        .reply_markup(InlineKeyboardMarkup::new(
                            Vec::<Vec<InlineKeyboardButton>>::new(),
                        ))
                        .await;
                }
            }
        }
        Err(e) => {
            tracing::warn!(
                source = parsed.platform.as_str(),
                error = %e,
                url = %parsed.normalized,
                "force download failed"
            );
            let _ = bot
                .edit_message_text(chat_id, msg.id, format!("Не удалось скачать: {e}"))
                .reply_markup(InlineKeyboardMarkup::new(
                    Vec::<Vec<InlineKeyboardButton>>::new(),
                ))
                .await;
        }
    }

    app.hd_inflight.lock().await.remove(&inflight_key);
    Ok(())
}
