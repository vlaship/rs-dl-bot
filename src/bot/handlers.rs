//! Message handlers: /start, /id, link interception, reactions, replies.

use crate::bot::App;
use crate::downloader::{hd_button_label, DownloadError, MediaItem, Quality, VideoMeta};
use crate::url_parser;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use teloxide::prelude::*;
use teloxide::types::{
    ChatAction, FileId, InlineKeyboardButton, InlineKeyboardMarkup, InputFile, InputMedia,
    InputMediaPhoto, InputMediaVideo, Message, MessageEntityKind, MessageId, ParseMode,
    ReactionType, ReplyParameters,
};
use teloxide::utils::command::BotCommands;
use tokio::time::{sleep, Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPart {
    kind: String,
    id: String,
}

fn parse_cache_parts(json: &str) -> Vec<CachedPart> {
    if let Ok(parts) = serde_json::from_str::<Vec<CachedPart>>(json) {
        return parts;
    }
    // Legacy: plain string array → treat as photos/videos by kind of parent cache.
    if let Ok(ids) = serde_json::from_str::<Vec<String>>(json) {
        return ids
            .into_iter()
            .map(|id| CachedPart {
                kind: "photo".into(),
                id,
            })
            .collect();
    }
    Vec::new()
}

#[derive(BotCommands, Clone)]
#[command(rename_rule = "lowercase")]
enum Command {
    #[command(description = "start")]
    Start,
    #[command(description = "show chat and user ids")]
    Id,
}

fn looks_restricted(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("private")
        || e.contains("login")
        || e.contains("age")
        || e.contains("18+")
        || e.contains("nsfw")
        || e.contains("geo")
        || e.contains("region")
        || e.contains("not available")
        || e.contains("sign in")
}

fn input_media_video(v: &VideoMeta) -> InputMediaVideo {
    let mut im = InputMediaVideo::new(InputFile::file(&v.path)).supports_streaming(true);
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
    im
}

pub async fn message_handler(bot: Bot, msg: Message, app: App) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let user_id = msg.from.as_ref().map(|u| u.id.0);

    if let Some(text) = msg.text() {
        if let Ok(cmd) = Command::parse(text, app.bot_username.as_str()) {
            match cmd {
                Command::Start => {
                    bot.send_message(
                        chat_id,
                        "Пришлите ссылку на пост или видео — скачаю в 720p. Кнопка HD появится, если есть качество выше.",
                    )
                    .await?;
                    return Ok(());
                }
                Command::Id => {
                    let uid = user_id.unwrap_or(0);
                    bot.send_message(chat_id, format!("chat_id: {chat_id}\nuser_id: {uid}"))
                        .await?;
                    return Ok(());
                }
            }
        }
    }

    if !app.cfg.is_authorized(chat_id.0, user_id) {
        return Ok(());
    }

    let urls = extract_message_urls(&msg);
    if urls.is_empty() {
        return Ok(());
    }

    let _ = bot
        .set_message_reaction(chat_id, msg.id)
        .reaction([ReactionType::Emoji {
            emoji: "⏳".into(),
        }])
        .await;

    let received: Vec<&str> = urls.iter().map(|u| u.normalized.as_str()).collect();
    tracing::info!(count = urls.len(), chat_id = chat_id.0, urls = ?received, "queued urls");

    tokio::spawn(async move {
        let action_bot = bot.clone();
        let action_chat = chat_id;
        let action_task = tokio::spawn(async move {
            loop {
                let _ = action_bot
                    .send_chat_action(action_chat, ChatAction::UploadDocument)
                    .await;
                sleep(Duration::from_secs(4)).await;
            }
        });

        let multiple = urls.len() > 1;
        let mut join_set = tokio::task::JoinSet::new();
        for url in urls {
            join_set.spawn(process_single_url(
                bot.clone(),
                msg.clone(),
                app.clone(),
                url,
                multiple,
            ));
        }

        let mut any_failed = false;
        while let Some(res) = join_set.join_next().await {
            if !matches!(res, Ok(true)) {
                any_failed = true;
            }
        }

        action_task.abort();

        if any_failed {
            react_fail(&bot, &msg).await;
        } else {
            let _ = bot
                .set_message_reaction(chat_id, msg.id)
                .reaction(Vec::<ReactionType>::new())
                .await;
        }
    });

    Ok(())
}

fn extract_message_urls(msg: &Message) -> Vec<url_parser::ParsedUrl> {
    let mut urls = msg
        .text()
        .or(msg.caption())
        .map(url_parser::extract_media_urls)
        .unwrap_or_default();
    let mut seen: HashSet<String> = urls.iter().map(|u| u.normalized.clone()).collect();

    if let Some(entities) = msg.entities().or(msg.caption_entities()) {
        for entity in entities {
            if let MessageEntityKind::TextLink { url } = &entity.kind {
                if let Some(parsed) = url_parser::parse_media_url(url.as_str()) {
                    if seen.insert(parsed.normalized.clone()) {
                        urls.push(parsed);
                    }
                }
            }
        }
    }

    urls
}

async fn process_single_url(
    bot: Bot,
    msg: Message,
    app: App,
    url: url_parser::ParsedUrl,
    multiple: bool,
) -> bool {
    let chat_id = msg.chat.id;
    let parsed = app.dl.resolve_url(&url).await;

    // Cache hit: reply immediately without waiting on the download semaphore.
    if let Ok(Some(cached)) = app.db.get_cache(&parsed.normalized, Quality::P720.cache_key()) {
        let parts = parse_cache_parts(&cached.file_ids_json);
        let cache_ok = if cached.kind == "video" {
            if let Some(part) = parts.first() {
                match send_cached_video(
                    &bot,
                    &msg,
                    &app,
                    &parsed,
                    part,
                    cached.max_height,
                    cached.caption.as_deref(),
                )
                .await
                {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!(error = %e, "cached video send failed");
                        false
                    }
                }
            } else {
                false
            }
        } else if !parts.is_empty() {
            match send_cached_parts(&bot, &msg, &parts, &parsed.normalized, cached.caption.as_deref()).await {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!(error = %e, "cached album send failed");
                    false
                }
            }
        } else {
            false
        };
        if cache_ok {
            tracing::info!(source = parsed.platform.as_str(), url = %parsed.normalized, "served from cache");
            return true;
        }
    }

    let permit = match app.sem.clone().acquire_owned().await {
        Ok(p) => p,
        Err(_) => return false,
    };

    tracing::info!(source = parsed.platform.as_str(), url = %parsed.normalized, "downloading");
    let result = download_and_send(&bot, &msg, &app, &parsed).await;
    drop(permit);

    match result {
        Ok(()) => {
            tracing::info!(source = parsed.platform.as_str(), url = %parsed.normalized, "download done");
            true
        }
        Err(e) => {
            if let Some(DownloadError::DurationExceeded {
                duration_secs,
                limit_secs,
            }) = e.downcast_ref::<DownloadError>()
            {
                tracing::warn!(
                    source = parsed.platform.as_str(),
                    error = %e,
                    url = %parsed.normalized,
                    "duration limit exceeded"
                );
                if let Ok(short) =
                    app.db
                        .create_callback(&parsed.normalized, chat_id.0, msg.id.0, None)
                {
                    let text = if multiple {
                        format!(
                            "⏱ Видео длиннее лимита ({duration_secs} с > {limit_secs} с): {}",
                            parsed.normalized
                        )
                    } else {
                        format!("⏱ Видео длиннее лимита ({duration_secs} с > {limit_secs} с).")
                    };
                    let kb = InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
                        "⬇️ Всё равно скачать",
                        format!("force:{short}"),
                    )]]);
                    let _ = bot
                        .send_message(chat_id, text)
                        .reply_parameters(ReplyParameters::new(msg.id))
                        .reply_markup(kb)
                        .await;
                }
                return false;
            }

            let err = e.to_string();
            tracing::warn!(source = parsed.platform.as_str(), error = %err, url = %parsed.normalized, "download failed");
            if msg.chat.is_private() {
                let text = if multiple {
                    format!("Не удалось скачать ({}): {err}", parsed.normalized)
                } else {
                    format!("Не удалось скачать: {err}")
                };
                let _ = bot
                    .send_message(chat_id, text)
                    .reply_parameters(ReplyParameters::new(msg.id))
                    .await;
            } else if looks_restricted(&err) {
                let short: String = {
                    let s: String = err.chars().take(120).collect();
                    if s.chars().count() < err.chars().count() {
                        format!("{s}…")
                    } else {
                        s
                    }
                };
                if let Ok(m) = bot
                    .send_message(chat_id, format!("😢 {short}"))
                    .reply_parameters(ReplyParameters::new(msg.id))
                    .await
                {
                    let bot2 = bot.clone();
                    tokio::spawn(async move {
                        sleep(Duration::from_secs(15)).await;
                        let _ = bot2.delete_message(m.chat.id, m.id).await;
                    });
                }
            }
            false
        }
    }
}

async fn react_fail(bot: &Bot, msg: &Message) {
    let _ = bot
        .set_message_reaction(msg.chat.id, msg.id)
        .reaction([ReactionType::Emoji {
            emoji: "😢".into(),
        }])
        .await;
}

fn hd_markup(label: &str, short: &str) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        label.to_string(),
        format!("hd:{short}"),
    )]])
}

fn escape_html_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_html_attr(s: &str) -> String {
    escape_html_text(s).replace('"', "&quot;")
}

/// Format an HTML caption linking `post` to the original URL with optional post text.
pub(crate) fn format_caption(url: &str, text: Option<&str>) -> String {
    let escaped_url = escape_html_attr(url);
    let trimmed = text.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        Some(t) => {
            let truncated: String = t.chars().take(900).collect();
            let suffix = if truncated.chars().count() < t.chars().count() {
                "…"
            } else {
                ""
            };
            let escaped_text = escape_html_text(&truncated);
            format!("<a href=\"{escaped_url}\">post</a>\n{escaped_text}{suffix}")
        }
        None => format!("<a href=\"{escaped_url}\">post</a>"),
    }
}

async fn send_cached_video(
    bot: &Bot,
    msg: &Message,
    app: &App,
    parsed: &url_parser::ParsedUrl,
    part: &CachedPart,
    max_height: Option<u32>,
    caption: Option<&str>,
) -> anyhow::Result<()> {
    let cap = format_caption(&parsed.normalized, caption);
    let mut req = bot
        .send_video(msg.chat.id, InputFile::file_id(FileId(part.id.clone())))
        .supports_streaming(true)
        .caption(cap)
        .parse_mode(ParseMode::Html)
        .reply_parameters(ReplyParameters::new(msg.id));
    if let Some(label) = hd_button_label(max_height) {
        let short = app
            .db
            .create_callback(&parsed.normalized, msg.chat.id.0, 0, max_height)?;
        req = req.reply_markup(hd_markup(&label, &short));
        let sent = req.await?;
        let _ = app.db.update_callback_message(&short, sent.id.0);
    } else {
        req.await?;
    }
    Ok(())
}

async fn download_and_send(
    bot: &Bot,
    msg: &Message,
    app: &App,
    parsed: &url_parser::ParsedUrl,
) -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let res = app
        .dl
        .download_into(parsed, Quality::P720, tmp.path())
        .await?;

    send_items(
        bot,
        msg.chat.id,
        msg.id,
        app,
        parsed,
        &res.items,
        res.caption.as_deref(),
    )
    .await?;
    Ok(())
}

async fn send_cached_parts(
    bot: &Bot,
    msg: &Message,
    parts: &[CachedPart],
    url: &str,
    caption: Option<&str>,
) -> anyhow::Result<()> {
    let cap = format_caption(url, caption);
    let mut media: Vec<InputMedia> = Vec::new();
    let mut audios: Vec<String> = Vec::new();

    for p in parts {
        match p.kind.as_str() {
            "video" => {
                media.push(InputMedia::Video(
                    InputMediaVideo::new(InputFile::file_id(FileId(p.id.clone())))
                        .supports_streaming(true),
                ));
            }
            "audio" => audios.push(p.id.clone()),
            _ => {
                media.push(InputMedia::Photo(InputMediaPhoto::new(InputFile::file_id(
                    FileId(p.id.clone()),
                ))));
            }
        }
    }

    if media.len() == 1 {
        match &media[0] {
            InputMedia::Photo(p) => {
                bot.send_photo(msg.chat.id, p.media.clone())
                    .caption(cap)
                    .parse_mode(ParseMode::Html)
                    .reply_parameters(ReplyParameters::new(msg.id))
                    .await?;
            }
            InputMedia::Video(v) => {
                bot.send_video(msg.chat.id, v.media.clone())
                    .supports_streaming(true)
                    .caption(cap)
                    .parse_mode(ParseMode::Html)
                    .reply_parameters(ReplyParameters::new(msg.id))
                    .await?;
            }
            _ => {}
        }
    } else {
        for (chunk_idx, chunk) in media.chunks(10).enumerate() {
            if chunk.is_empty() {
                continue;
            }
            if chunk.len() == 1 {
                match &chunk[0] {
                    InputMedia::Photo(p) => {
                        let mut req = bot
                            .send_photo(msg.chat.id, p.media.clone())
                            .reply_parameters(ReplyParameters::new(msg.id));
                        if chunk_idx == 0 {
                            req = req.caption(cap.clone()).parse_mode(ParseMode::Html);
                        }
                        req.await?;
                    }
                    InputMedia::Video(v) => {
                        let mut req = bot
                            .send_video(msg.chat.id, v.media.clone())
                            .supports_streaming(true)
                            .reply_parameters(ReplyParameters::new(msg.id));
                        if chunk_idx == 0 {
                            req = req.caption(cap.clone()).parse_mode(ParseMode::Html);
                        }
                        req.await?;
                    }
                    _ => {}
                }
            } else {
                let mut group = chunk.to_vec();
                if chunk_idx == 0 {
                    if let Some(first) = group.first_mut() {
                        match first {
                            InputMedia::Photo(p) => {
                                p.caption = Some(cap.clone());
                                p.parse_mode = Some(ParseMode::Html);
                            }
                            InputMedia::Video(v) => {
                                v.caption = Some(cap.clone());
                                v.parse_mode = Some(ParseMode::Html);
                            }
                            _ => {}
                        }
                    }
                }
                bot.send_media_group(msg.chat.id, group)
                    .reply_parameters(ReplyParameters::new(msg.id))
                    .await?;
            }
        }
    }

    for id in audios {
        bot.send_audio(msg.chat.id, InputFile::file_id(FileId(id)))
            .reply_parameters(ReplyParameters::new(msg.id))
            .await?;
    }
    Ok(())
}

async fn send_single_video(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    app: &App,
    parsed: &url_parser::ParsedUrl,
    v: &VideoMeta,
    caption: Option<&str>,
) -> anyhow::Result<()> {
    let cap = format_caption(&parsed.normalized, caption);
    let short = if hd_button_label(v.max_height).is_some() {
        Some(
            app.db
                .create_callback(&parsed.normalized, chat_id.0, 0, v.max_height)?,
        )
    } else {
        None
    };

    let mut req = bot
        .send_video(chat_id, InputFile::file(&v.path))
        .supports_streaming(true)
        .caption(cap)
        .parse_mode(ParseMode::Html)
        .reply_parameters(ReplyParameters::new(reply_to));
    if v.width > 0 && v.height > 0 {
        req = req.width(v.width).height(v.height);
    }
    if v.duration > 0.0 {
        req = req.duration(v.duration.round() as u32);
    }
    if let Some(th) = &v.thumbnail {
        req = req.thumbnail(InputFile::file(th));
    }
    if let (Some(label), Some(short)) = (hd_button_label(v.max_height), short.as_deref()) {
        req = req.reply_markup(hd_markup(&label, short));
    }

    let sent = req.await?;
    if let Some(short) = short {
        let _ = app.db.update_callback_message(&short, sent.id.0);
    }
    if let Some(fid) = sent.video().map(|v| v.file.id.to_string()) {
        let json = serde_json::to_string(&[CachedPart {
            kind: "video".into(),
            id: fid,
        }])?;
        app.db.put_cache(
            &parsed.normalized,
            Quality::P720.cache_key(),
            &json,
            "video",
            v.max_height,
            caption,
        )?;
    }
    Ok(())
}

pub(crate) async fn send_items(
    bot: &Bot,
    chat_id: ChatId,
    reply_to: MessageId,
    app: &App,
    parsed: &url_parser::ParsedUrl,
    items: &[MediaItem],
    caption: Option<&str>,
) -> anyhow::Result<()> {
    let cap = format_caption(&parsed.normalized, caption);
    let videos: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            MediaItem::Video(v) => Some(v),
            _ => None,
        })
        .collect();
    let photos: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            MediaItem::Photo(p) => Some(p),
            _ => None,
        })
        .collect();
    let audios: Vec<_> = items
        .iter()
        .filter_map(|i| match i {
            MediaItem::Audio(a) => Some(a),
            _ => None,
        })
        .collect();

    if photos.is_empty() && videos.len() == 1 && audios.is_empty() {
        return send_single_video(bot, chat_id, reply_to, app, parsed, videos[0], caption).await;
    }

    if photos.len() == 1 && videos.is_empty() && audios.is_empty() {
        let sent = bot
            .send_photo(chat_id, InputFile::file(&photos[0].path))
            .caption(cap)
            .parse_mode(ParseMode::Html)
            .reply_parameters(ReplyParameters::new(reply_to))
            .await?;
        if let Some(fid) = sent.photo().and_then(|p| p.last()).map(|p| p.file.id.to_string())
        {
            let json = serde_json::to_string(&[CachedPart {
                kind: "photo".into(),
                id: fid,
            }])?;
            app.db.put_cache(
                &parsed.normalized,
                Quality::P720.cache_key(),
                &json,
                "album",
                None,
                caption,
            )?;
        }
        return Ok(());
    }

    // Mixed / multi: preserve original item order.
    let visual: Vec<&MediaItem> = items
        .iter()
        .filter(|i| matches!(i, MediaItem::Video(_) | MediaItem::Photo(_)))
        .collect();
    let mut cache_parts: Vec<CachedPart> = Vec::new();

    for (chunk_idx, chunk) in visual.chunks(10).enumerate() {
        if chunk.is_empty() {
            continue;
        }
        if chunk.len() == 1 {
            match chunk[0] {
                MediaItem::Photo(p) => {
                    let mut req = bot
                        .send_photo(chat_id, InputFile::file(&p.path))
                        .reply_parameters(ReplyParameters::new(reply_to));
                    if chunk_idx == 0 {
                        req = req.caption(cap.clone()).parse_mode(ParseMode::Html);
                    }
                    let sent = req.await?;
                    if let Some(fid) =
                        sent.photo().and_then(|ps| ps.last()).map(|p| p.file.id.to_string())
                    {
                        cache_parts.push(CachedPart {
                            kind: "photo".into(),
                            id: fid,
                        });
                    }
                }
                MediaItem::Video(v) => {
                    let mut req = bot
                        .send_video(chat_id, InputFile::file(&v.path))
                        .supports_streaming(true)
                        .reply_parameters(ReplyParameters::new(reply_to));
                    if v.width > 0 && v.height > 0 {
                        req = req.width(v.width).height(v.height);
                    }
                    if v.duration > 0.0 {
                        req = req.duration(v.duration.round() as u32);
                    }
                    if let Some(th) = &v.thumbnail {
                        req = req.thumbnail(InputFile::file(th));
                    }
                    if chunk_idx == 0 {
                        req = req.caption(cap.clone()).parse_mode(ParseMode::Html);
                    }
                    let sent = req.await?;
                    if let Some(fid) = sent.video().map(|v| v.file.id.to_string()) {
                        cache_parts.push(CachedPart {
                            kind: "video".into(),
                            id: fid,
                        });
                    }
                }
                _ => {}
            }
        } else {
            let mut media: Vec<InputMedia> = chunk
                .iter()
                .map(|i| match i {
                    MediaItem::Photo(p) => {
                        InputMedia::Photo(InputMediaPhoto::new(InputFile::file(&p.path)))
                    }
                    MediaItem::Video(v) => InputMedia::Video(input_media_video(v)),
                    _ => unreachable!(),
                })
                .collect();
            if chunk_idx == 0 {
                if let Some(first) = media.first_mut() {
                    match first {
                        InputMedia::Photo(p) => {
                            p.caption = Some(cap.clone());
                            p.parse_mode = Some(ParseMode::Html);
                        }
                        InputMedia::Video(v) => {
                            v.caption = Some(cap.clone());
                            v.parse_mode = Some(ParseMode::Html);
                        }
                        _ => {}
                    }
                }
            }
            let sent = bot
                .send_media_group(chat_id, media)
                .reply_parameters(ReplyParameters::new(reply_to))
                .await?;
            for m in sent {
                if let Some(fid) = m.video().map(|v| v.file.id.to_string()) {
                    cache_parts.push(CachedPart {
                        kind: "video".into(),
                        id: fid,
                    });
                } else if let Some(fid) =
                    m.photo().and_then(|ps| ps.last()).map(|p| p.file.id.to_string())
                {
                    cache_parts.push(CachedPart {
                        kind: "photo".into(),
                        id: fid,
                    });
                }
            }
        }
    }

    for a in audios {
        let sent = bot
            .send_audio(chat_id, InputFile::file(&a.path))
            .reply_parameters(ReplyParameters::new(reply_to))
            .await?;
        if let Some(fid) = sent.audio().map(|a| a.file.id.to_string()) {
            cache_parts.push(CachedPart {
                kind: "audio".into(),
                id: fid,
            });
        }
    }

    if !cache_parts.is_empty() {
        let json = serde_json::to_string(&cache_parts)?;
        app.db.put_cache(
            &parsed.normalized,
            Quality::P720.cache_key(),
            &json,
            "album",
            None,
            caption,
        )?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::format_caption;

    #[test]
    fn formats_caption_with_post_link_and_escaped_text() {
        let cap = format_caption(
            "https://x.com/user/status/1?a=1&b=2",
            Some("  Hello <world> & friends  "),
        );
        assert_eq!(
            cap,
            "<a href=\"https://x.com/user/status/1?a=1&amp;b=2\">post</a>\nHello &lt;world&gt; &amp; friends"
        );
    }

    #[test]
    fn formats_caption_without_text() {
        assert_eq!(
            format_caption("https://instagram.com/reel/abc/", None),
            "<a href=\"https://instagram.com/reel/abc/\">post</a>"
        );
        assert_eq!(
            format_caption("https://instagram.com/reel/abc/", Some("   ")),
            "<a href=\"https://instagram.com/reel/abc/\">post</a>"
        );
    }

    #[test]
    fn truncates_long_caption_text() {
        let long = "a".repeat(950);
        let cap = format_caption("https://x.com/u/status/1", Some(&long));
        assert!(cap.ends_with('…'));
        assert_eq!(
            cap.chars().count(),
            "<a href=\"https://x.com/u/status/1\">post</a>\n".chars().count() + 901
        );
    }
}
