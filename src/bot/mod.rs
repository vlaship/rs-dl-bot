//! Telegram bot routing.

pub mod callbacks;
pub mod handlers;

use crate::config::Config;
use crate::db::Db;
use crate::downloader::Orchestrator;
use std::collections::HashSet;
use std::sync::Arc;
use teloxide::dispatching::UpdateFilterExt;
use teloxide::prelude::*;
use teloxide::update_listeners::Polling;
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone)]
pub struct App {
    pub cfg: Arc<Config>,
    pub db: Arc<Db>,
    pub dl: Arc<Orchestrator>,
    pub sem: Arc<Semaphore>,
    pub bot_username: Arc<String>,
    pub hd_inflight: Arc<Mutex<HashSet<String>>>,
}

pub async fn run(app: App, bot: Bot) -> ResponseResult<()> {
    let handler = dptree::entry()
        .branch(Update::filter_message().endpoint(handlers::message_handler))
        .branch(Update::filter_callback_query().endpoint(callbacks::callback_handler));

    Dispatcher::builder(bot.clone(), handler)
        .dependencies(dptree::deps![app])
        .distribution_function(|_| None::<()>)
        .enable_ctrlc_handler()
        .build()
        .dispatch_with_listener(
            Polling::builder(bot).build(),
            LoggingErrorHandler::new(),
        )
        .await;

    Ok(())
}
