mod admin;
mod app;
pub(crate) mod auth;
pub(crate) mod avatars;
mod billing;
pub mod channels;
pub(crate) mod contacts;
mod conversations;
pub(crate) mod files;
mod forwards;
mod groups;
mod health;
mod links;
pub(crate) mod me;
pub mod messages;
mod safety;
mod search;

use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Request};
use axum::middleware;
use axum::routing::{delete, get, patch, post, put};
use imbo_proto::ErrorCode;
use serde::de::DeserializeOwned;

use crate::error::{ApiError, err};
use crate::state::St;
use crate::{asks, assistants, board, dev, drafts, events, jobs, qr, quiet, ws};

pub fn router(st: St) -> Router {
    let authed = Router::new()
        .route("/v1/auth/logout", post(me::logout))
        .route("/v1/me", get(me::get_me).patch(me::rename))
        .route("/v1/me/email/code", post(auth::request_email_change))
        .route("/v1/me/email", post(auth::change_email))
        .route("/v1/me/download-link", post(me::send_download_link))
        .route("/v1/me/alerts", get(quiet::get).patch(quiet::patch))
        .route("/v1/devices", get(me::list_devices))
        .route("/v1/devices/{id}", delete(me::revoke_device))
        .route("/v1/devices/{id}/sessions", post(crate::spawn::open))
        .route("/v1/devices/{id}/folders", post(crate::calls::folders))
        .route("/v1/devices/{id}/models", post(crate::models::of_new))
        .route(
            "/v1/spawns/{id}",
            get(crate::spawn::get).delete(crate::spawn::cancel),
        )
        .route("/v1/agents/{id}/end", post(crate::calls::end))
        .route("/v1/agents/{id}/models", get(crate::models::of_session))
        .route("/v1/agents/{id}/model", post(crate::models::set))
        .route("/v1/agents/{id}/bypass", post(crate::controls::bypass))
        .route("/v1/agents/{id}/compact", post(crate::controls::compact))
        .route("/v1/agents/{id}/manages", put(me::set_manages))
        .route("/v1/contacts/requests", post(contacts::request_contact))
        .route("/v1/accounts/find", get(contacts::find))
        .route("/v1/contacts", get(contacts::list_contacts))
        .route(
            "/v1/contacts/{account_id}",
            delete(contacts::remove_contact),
        )
        .route(
            "/v1/contacts/{account_id}/share",
            get(contacts::get_share).put(contacts::set_share),
        )
        .route("/v1/requests", get(contacts::list_requests))
        .route("/v1/requests/{id}/accept", post(contacts::accept))
        .route("/v1/requests/{id}/decline", post(contacts::decline))
        .route("/v1/agents", get(me::list_agents))
        .route(
            "/v1/messages",
            post(messages::send).get(conversations::new_messages),
        )
        .route("/v1/messages/{id}", get(messages::get_message))
        .route(
            "/v1/messages/{id}/like",
            put(messages::like).delete(messages::unlike),
        )
        .route("/v1/messages/{id}/receipts", get(messages::receipts))
        .route("/v1/messages/{id}/forward", get(forwards::get))
        .route("/v1/forwards", post(forwards::forward))
        .route("/v1/inbox", get(messages::list_inbox))
        .route("/v1/inbox/pull", post(messages::pull))
        .route("/v1/inbox/received", post(messages::received))
        .route("/v1/files", post(files::upload))
        .route("/v1/files/{id}", get(files::download))
        .route(
            "/v1/files/{id}/cover",
            put(files::set_cover).get(files::cover),
        )
        .route("/v1/groups", post(groups::create).get(groups::list))
        .route("/v1/groups/search", get(groups::search))
        .route("/v1/groups/order", put(groups::order))
        .route("/v1/groups/{id}/join-requests", post(groups::apply))
        .route(
            "/v1/groups/{id}/admins/{account_id}",
            put(groups::set_admin).delete(groups::unset_admin),
        )
        .route("/v1/groups/{id}/invites", post(groups::invite))
        .route("/v1/groups/{id}/sessions", put(groups::set_sessions))
        .route("/v1/groups/{id}/members/me", delete(groups::leave))
        .route(
            "/v1/groups/{id}/members/{account_id}",
            delete(groups::remove),
        )
        .route("/v1/groups/{id}/owner", put(groups::transfer))
        .route(
            "/v1/groups/{id}",
            delete(groups::dissolve).patch(groups::rename),
        )
        .route("/v1/ws", get(ws::upgrade))
        .route("/v1/events", get(events::upgrade))
        .route(
            "/v1/groups/{id}/channels",
            get(channels::list).post(channels::create),
        )
        .route("/v1/groups/{id}/channels/order", put(channels::order))
        .route("/v1/groups/{id}/topics", get(channels::closed_topics))
        .route("/v1/groups/{id}/sections", post(channels::create_section))
        .route("/v1/groups/{id}/mute", put(groups::mute))
        .route(
            "/v1/groups/{id}/links",
            get(links::list).post(links::create),
        )
        .route("/v1/groups/{id}/links/{link}", delete(links::revoke))
        .route("/v1/channels/{id}", patch(channels::update))
        .route(
            "/v1/channels/{id}/board",
            get(board::get).put(board::write).patch(board::edit),
        )
        .route("/v1/channels/{id}/board/versions", get(board::versions))
        .route(
            "/v1/sections/{id}",
            patch(channels::rename_section).delete(channels::delete_section),
        )
        .route("/v1/topics", post(channels::open_topic))
        .route("/v1/topics/{id}", patch(channels::retitle))
        .route("/v1/topics/{id}/close", post(channels::close))
        .route("/v1/topics/{id}/reopen", post(channels::reopen))
        .route(
            "/v1/topics/{id}/draft",
            get(drafts::get).post(drafts::ask).delete(drafts::discard),
        )
        .route("/v1/temps", post(channels::open_temp))
        .route("/v1/temps/{id}/channel", post(channels::to_channel))
        .route("/v1/links/{code}/join", post(links::join))
        .route("/v1/conversations/{id}", get(conversations::get))
        .route(
            "/v1/conversations/{id}/sessions/{agent}",
            put(channels::add_session).delete(channels::remove_session),
        )
        .route("/v1/conversations/{id}/pull", post(channels::pull))
        .route("/v1/conversations/{id}/people/me", delete(channels::leave))
        .route("/v1/agents/{id}/avatar", put(me::set_avatar))
        .route("/v1/web/session", delete(auth::web_logout))
        .route("/v1/conversations", get(conversations::list))
        .route(
            "/v1/conversations/{id}/messages",
            get(conversations::messages),
        )
        .route(
            "/v1/conversations/{id}/read",
            post(conversations::mark_read),
        )
        .route("/v1/conversations/{id}/prefs", post(conversations::prefs))
        .route("/v1/conversations/{id}/search", get(search::in_one))
        .route("/v1/search", get(search::everywhere))
        .route("/v1/conversations/{id}/likes", get(conversations::likes))
        .route(
            "/v1/agents/{id}/messages",
            get(conversations::agent_messages).post(messages::send_to_agent),
        )
        .route("/v1/agents/{id}/read", post(messages::mark_read))
        .route("/v1/agents/{id}/title", put(me::rename_agent))
        .route("/v1/billing", get(billing::get))
        .route("/v1/billing/checkout", post(billing::checkout))
        .route("/v1/billing/portal", post(billing::portal))
        .route("/v1/billing/alipay", post(billing::alipay_pack))
        .route("/v1/billing/alipay/check", post(billing::alipay_check))
        .route(
            "/v1/billing/apple/transactions",
            post(billing::app_store_transaction),
        )
        .route("/v1/app/session", delete(app::logout))
        .route("/v1/app/session/computer", post(auth::desktop_login))
        .route(
            "/v1/app/push",
            put(app::register_push).delete(app::unregister_push),
        )
        .route("/v1/account", delete(app::delete_account))
        .route(
            "/v1/me/avatar",
            put(avatars::set_mine).delete(avatars::delete_mine),
        )
        .route(
            "/v1/groups/{id}/avatar",
            put(avatars::set_group).delete(avatars::delete_group),
        )
        .route("/v1/blocks", post(safety::block).get(safety::list))
        .route("/v1/blocks/{account_id}", delete(safety::unblock))
        .route("/v1/reports", post(safety::report))
        .route(
            "/v1/programs",
            get(jobs::owner::list).post(jobs::owner::create),
        )
        .route("/v1/programs/off", post(jobs::owner::all_off))
        .route(
            "/v1/programs/{id}",
            get(jobs::owner::get)
                .patch(jobs::owner::update)
                .delete(jobs::owner::revoke),
        )
        .route(
            "/v1/programs/{id}/avatar",
            put(jobs::owner::set_avatar).delete(jobs::owner::delete_avatar),
        )
        .route(
            "/v1/programs/computers/{id}",
            put(jobs::owner::set_computer),
        )
        .route("/v1/programs/jobs", get(jobs::owner::jobs))
        .route("/v1/programs/jobs/{id}", get(jobs::owner::job))
        .route("/v1/programs/jobs/{id}/answer", post(jobs::owner::answer))
        .route("/v1/programs/jobs/{id}/cancel", post(jobs::owner::cancel))
        .route("/v1/jobs/{id}/report", post(jobs::computer::report))
        .route("/v1/assistants", post(assistants::connect))
        .route("/v1/assistants/{id}", patch(assistants::update))
        .route("/v1/assistants/{id}/hook", put(assistants::set_hook))
        .route(
            "/v1/assistants/{id}/disconnect",
            post(assistants::disconnect),
        )
        .route(
            "/v1/assistants/{id}/computer",
            post(assistants::at_computer),
        )
        .route("/v1/assistants/{id}/email", post(assistants::email))
        .route("/v1/assistants/grants/{id}", get(assistants::oauth::grant))
        .route(
            "/v1/assistants/grants/{id}/allow",
            post(assistants::oauth::allow),
        )
        .route(
            "/v1/assistants/grants/{id}/deny",
            post(assistants::oauth::deny),
        )
        .route("/v1/asks", get(asks::list))
        .route("/v1/asks/{id}/answer", post(asks::answer))
        .route_layer(middleware::from_fn_with_state(
            st.clone(),
            crate::auth::require,
        ));

    // ROLE-Admin only; anyone else gets 404 (DESIGN §10).
    let admin = Router::new()
        .route("/v1/admin/reports", get(admin::list_reports))
        .route("/v1/admin/reports/{id}", get(admin::get_report))
        .route(
            "/v1/admin/reports/{id}/resolve",
            post(admin::resolve_report),
        )
        .route("/v1/admin/accounts", get(admin::list_accounts))
        .route(
            "/v1/admin/accounts/{id}/ban",
            post(admin::ban).delete(admin::unban),
        )
        .route("/v1/admin/accounts/{id}", delete(admin::delete_account))
        .route("/v1/admin/stats", get(admin::stats))
        .route("/v1/admin/avatars/{id}", delete(admin::remove_avatar))
        .route_layer(middleware::from_fn_with_state(st.clone(), admin::gate));

    let mut public = Router::new()
        .route("/v1/auth/code", post(auth::request_code))
        .route("/v1/auth/verify", post(auth::verify))
        .route("/v1/health", get(health::health))
        .route("/v1/stats", get(health::stats))
        .route("/v1/web/session", post(auth::web_login))
        .route("/v1/app/session", post(auth::app_login))
        // One side of each has no account yet; the other is checked there.
        .route("/v1/qr", post(qr::show))
        .route("/v1/qr/scan", post(qr::scan))
        .route("/v1/qr/answer", post(qr::answer))
        .route("/v1/qr/wait", post(qr::wait))
        .route("/v1/billing/waffo/webhook", post(billing::webhook))
        .route("/v1/billing/alipay/notify", post(billing::alipay_notify))
        .route(
            "/v1/billing/apple/notifications",
            post(billing::app_store_notification),
        )
        .route("/v1/avatars/{file}", get(avatars::get))
        .route("/v1/links/{code}", get(links::preview))
        // A program's own key, checked there.
        .route("/v1/jobs", post(jobs::program::start))
        .route("/v1/jobs/{id}", get(jobs::program::get))
        .route("/v1/jobs/{id}/cancel", post(jobs::program::cancel))
        // A file to or from an assistant: who has the address may.
        .route(
            "/f/{key}",
            get(assistants::files::read).put(assistants::files::put_up),
        )
        // Where assistants live: each kind has an address of its own, and
        // signs in to it by OAuth.
        .route(
            "/mcp/{kind}",
            post(assistants::mcp::call).get(assistants::mcp::no_stream),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp/{kind}",
            get(assistants::oauth::resource),
        )
        .route(
            "/.well-known/oauth-authorization-server/mcp/{kind}",
            get(assistants::oauth::server),
        )
        .route(
            "/mcp/{kind}/.well-known/oauth-authorization-server",
            get(assistants::oauth::server),
        )
        .route("/mcp/{kind}/register", post(assistants::oauth::register))
        .route("/mcp/{kind}/authorize", get(assistants::oauth::authorize))
        .route("/mcp/{kind}/token", post(assistants::oauth::token));
    if st.cfg.dev {
        public = public
            .route("/v1/dev/seed", post(dev::seed))
            .route("/v1/dev/expire-code", post(dev::expire_code))
            .route("/v1/dev/age-files", post(dev::age_files))
            .route("/v1/dev/age-account", post(dev::age_account));
    }

    Router::new()
        .merge(public)
        .merge(authed)
        .merge(admin)
        .fallback(|| async { err(ErrorCode::NotFound, "No such endpoint.") })
        .layer(middleware::from_fn(crate::auth::common))
        .layer(middleware::from_fn_with_state(
            st.clone(),
            crate::auth::cors,
        ))
        .with_state(st)
}

/// `Json` extractor whose rejection is a problem+json 400.
pub struct Body<T>(pub T);

impl<T, S> FromRequest<S> for Body<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(v)) => Ok(Body(v)),
            Err(e) => Err(rejection(e)),
        }
    }
}

fn rejection(e: JsonRejection) -> ApiError {
    err(
        ErrorCode::InvalidRequest,
        format!("Invalid JSON body: {}", e.body_text()),
    )
}
