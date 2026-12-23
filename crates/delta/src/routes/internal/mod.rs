use rocket::Route;

#[cfg(test)]
mod account_events;
mod fetch_account;
mod set_entitlement;

pub fn routes() -> Vec<Route> {
    routes![fetch_account::fetch_account, set_entitlement::set_entitlement]
}
