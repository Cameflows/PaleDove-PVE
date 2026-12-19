pub mod aff;
pub mod billing;
pub mod catalog;
pub mod instances;
pub mod node_ops;
pub mod nodes;
pub mod ping;
pub mod promotions;
pub mod security;
pub mod sites;
pub mod system;
pub mod themes;
pub mod users;

use axum::Router;

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(nodes::router())
        .merge(node_ops::router())
        .merge(catalog::router())
        .merge(instances::router())
        .merge(billing::router())
        .merge(aff::router())
        .merge(promotions::router())
        .merge(sites::router())
        .merge(ping::router())
        .merge(users::router())
        .merge(security::router())
        .merge(system::router())
        .merge(themes::router())
}
