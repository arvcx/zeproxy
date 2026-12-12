//! `/vend <item>`: vends anywhere, from gtmart.shop.
//!
//! Where `/vendfind` only knows the machines this client has walked past, this
//! searches the public [vend locator](https://gtmart.shop/vend) for a world
//! that sells the item, the price and how long ago the machine was seen.
//! Tapping a row warps to that world and, once inside, walks to the machine.
//!
//! The request runs on a separate OS thread with its own current-thread Tokio
//! runtime, so it never blocks the proxy loop. The result is polled from
//! [`Interceptor::tick`]. The page hands out a short-lived session (cookie +
//! token) that the JSON API requires, so the page is fetched first on every
//! search; only the fields we display are read.

use std::cmp::Ordering;
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use url::Url;

use super::commands::{go_to, say, warn};
use super::dialog::{Dialog, DialogReturn};
use super::interceptor::Interceptor;

const SITE: &str = "https://gtmart.shop/vend";
const API: &str = "https://gtmart.shop/api/vend/search";
const ORIGIN: &str = "https://gtmart.shop";
const TIMEOUT: Duration = Duration::from_secs(15);
/// Most rows the API returns in one search.
const LIMIT: u32 = 50;
/// Rows shown per dialog page.
const PAGE_SIZE: usize = 20;
/// How long to wait for a warp to land and our spawn position before giving up.
const TARGET_TIMEOUT: Duration = Duration::from_secs(15);
/// Vending Machine item icon.
const ICON: u32 = 2978;
/// gtmart.shop sits behind Cloudflare; a plain browser UA is what the page expects.
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

pub(super) type FetchResult = Result<Reply, &'static str>;

/// Sort order, matching the site's `order_by` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    #[default]
    Cheapest,
    Dearest,
    Newest,
}

impl Order {
    fn code(self) -> &'static str {
        match self {
            Self::Cheapest => "price_asc",
            Self::Dearest => "price_desc",
            Self::Newest => "newest",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cheapest => "cheapest",
            Self::Dearest => "dearest",
            Self::Newest => "newest",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Cheapest => Self::Dearest,
            Self::Dearest => Self::Newest,
            Self::Newest => Self::Cheapest,
        }
    }
}

/// The API answer for one search.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct Reply {
    item: Option<String>,
    #[serde(rename = "itemId")]
    item_id: Option<u32>,
    rows: Vec<Row>,
}

/// One world vending the item.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct Row {
    pub world: String,
    /// `> 0`: WL each. `< 0`: that many items per WL.
    pub price: i32,
    pub x: i32,
    pub y: i32,
    pub accessible: bool,
    /// Unix seconds when the machine was last seen.
    #[serde(rename = "updatedAt")]
    pub updated_at: u64,
}

/// The last search and the page shown, for the sort, page and row buttons.
#[derive(Debug, Default, Clone)]
pub struct Search {
    pub query: String,
    pub order: Order,
    pub item: String,
    pub item_id: u32,
    pub rows: Vec<Row>,
    pub page: usize,
}

impl Search {
    fn new(query: String, order: Order, reply: Reply) -> Self {
        Self {
            item: reply.item.unwrap_or_else(|| query.clone()),
            item_id: reply.item_id.unwrap_or(0),
            rows: reply.rows,
            order,
            query,
            page: 0,
        }
    }
}

/// Where to go after warping: the world to reach, and which item to look for.
#[derive(Debug, Default, Clone)]
pub struct Target {
    pub world: String,
    pub item: u32,
    pub name: String,
    /// When the warp started; bounds how long we wait for a position.
    pub at: Option<Instant>,
}

/// `/vend <item>`: searches gtmart.shop and opens the results dialog.
pub fn vend(ic: &mut Interceptor, args: &[&str]) {
    let query = args.join(" ").trim().to_string();
    if query.is_empty() {
        warn(ic, format!("Usage: {}vend <item name>", ic.cfg.command.prefix));
        return;
    }
    let order = ic.gtmart_last.as_ref().map_or(Order::default(), |s| s.order);
    start(ic, query, order);
}

fn start(ic: &mut Interceptor, query: String, order: Order) {
    let proxy = if ic.cfg.upstream.socks5.trim().is_empty() {
        None
    } else {
        Some(ic.cfg.upstream.socks5.clone())
    };
    let (tx, rx) = mpsc::channel();
    let name = query.clone();
    if std::thread::Builder::new()
        .name("gtmart-api".into())
        .spawn(move || {
            let reply = blocking_query(proxy, &name, order);
            let _ = tx.send((name, order, reply));
        })
        .is_err()
    {
        warn(ic, "could not start the search");
        return;
    }
    ic.gtmart_rx = Some(rx);
    say(ic, format!("Searching `w{query}`` on gtmart.shop..."));
}

/// Called from the proxy loop; never blocks.
pub(super) fn poll(ic: &mut Interceptor) {
    let Some(rx) = ic.gtmart_rx.take() else { return };
    match rx.try_recv() {
        Ok((query, order, Ok(reply))) => {
            ic.gtmart_last = Some(Search::new(query, order, reply));
            show(ic);
        }
        Ok((_, _, Err(message))) => warn(ic, message),
        Err(TryRecvError::Empty) => ic.gtmart_rx = Some(rx),
        Err(TryRecvError::Disconnected) => {}
    }
}

/// Builds and opens the results dialog for the current search.
fn show(ic: &mut Interceptor) {
    let Some(s) = ic.gtmart_last.clone() else { return };
    let now = super::vends::now();
    let pages = s.rows.len().div_ceil(PAGE_SIZE).max(1);
    let page = s.page.min(pages - 1);
    let icon = if s.item_id == 0 { ICON } else { s.item_id };

    let mut dialog = Dialog::new("vend")
        .title("Vend Finder", ICON)
        .text_input("query", "", &s.query, 30)
        .small("`sWorlds from `9gtmart.shop`` `s- tap one to warp there and walk to the machine.``")
        .spacer()
        .small(&format!("`w{}`` `s- {} result{}``", s.item, s.rows.len(), if s.rows.len() == 1 { "" } else { "s" }))
        .small(&format!("`sSorted by `w{}``", s.order.label()))
        .button("order", &format!("Sort: {}", s.order.label()));
    if pages > 1 {
        dialog = dialog.small(&format!("`sPage {} of {pages}``", page + 1));
    }

    if s.rows.is_empty() {
        dialog = dialog.spacer().text(&format!("Nobody sells `w{}`` on gtmart.shop right now.", s.item));
    } else {
        dialog = dialog.spacer();
        let start = page * PAGE_SIZE;
        for (i, row) in s.rows.iter().enumerate().skip(start).take(PAGE_SIZE) {
            let age = super::vends::age_short(row.updated_at, now);
            let full = if row.accessible { "" } else { "  `4full``" };
            let text = format!(
                "`w{}``  `2{}``  `s{} ago``  `9({},{})``{full}",
                row.world, price(row.price), age, row.x, row.y
            );
            dialog = dialog.item_button(icon, &text, &format!("go_{i}"));
        }
        if pages > 1 {
            dialog = dialog.spacer();
            if page > 0 {
                dialog = dialog.button("prev", "Previous page");
            }
            if page + 1 < pages {
                dialog = dialog.button("next", "Next page");
            }
        }
    }
    super::tools::show(ic, dialog, "Close", "Search");
}

pub(super) fn on_dialog(ic: &mut Interceptor, ret: &DialogReturn) -> bool {
    if ret.name != "vend" {
        return false;
    }
    match ret.button {
        Some("order") => {
            let Some(s) = ic.gtmart_last.as_mut() else { return true };
            s.order = s.order.next();
            let (query, order) = (s.query.clone(), s.order);
            start(ic, query, order);
        }
        Some("next") => {
            if let Some(s) = ic.gtmart_last.as_mut() {
                s.page += 1;
            }
            show(ic);
        }
        Some("prev") => {
            if let Some(s) = ic.gtmart_last.as_mut() {
                s.page = s.page.saturating_sub(1);
            }
            show(ic);
        }
        Some(b) if b.starts_with("go_") => {
            if let Some(i) = b[3..].parse::<usize>().ok() {
                warp_to(ic, i);
            }
        }
        _ => {
            let query = ret.field("query").unwrap_or_default().trim().to_string();
            if query.is_empty() {
                warn(ic, "Type an item name first");
                show(ic);
            } else {
                let order = ic.gtmart_last.as_ref().map_or(Order::default(), |s| s.order);
                start(ic, query, order);
            }
        }
    }
    true
}

/// Warps to the row's world, or walks to the machine if we are already there.
fn warp_to(ic: &mut Interceptor, index: usize) {
    let Some(s) = ic.gtmart_last.clone() else { return };
    let Some(row) = s.rows.get(index) else { return };
    let world = row.world.to_ascii_uppercase();
    if world.is_empty() {
        return warn(ic, "That result has no world");
    }
    let already = ic.world.as_ref().is_some_and(|m| m.name.eq_ignore_ascii_case(&world));
    ic.gtmart_target = Some(Target { world: world.clone(), item: s.item_id, name: s.item.clone(), at: Some(Instant::now()) });
    if !already {
        say(ic, format!("Warping to `w{world}`` to reach the vend"));
        go_to(ic, &world);
    }
}

/// Called every bridge loop. Once the warp lands and our position is known,
/// walk to the machine. Right after entering a world the client has not moved
/// yet, so the spawn position arrives a beat later; the walk is retried each
/// tick until it does instead of warning "move a little first".
pub(super) fn tick(ic: &mut Interceptor) {
    let Some(target) = ic.gtmart_target.clone() else { return };
    let in_world = ic.world.as_ref().is_some_and(|m| m.name.eq_ignore_ascii_case(&target.world));
    let ready = in_world && ic.session.pos.is_some() && ic.session.net_id.is_some();
    if !ready {
        if target.at.is_some_and(|t| t.elapsed() >= TARGET_TIMEOUT) {
            ic.gtmart_target = None;
            if in_world {
                warn(ic, "Couldn't reach the vend, walk a little and try again");
            }
        }
        return;
    }
    ic.gtmart_target = None;
    if !walk_to_item(ic, target.item, &target.name) {
        tracing::debug!("vend target in {} was not found", target.world);
    }
}

/// Walks to the vend selling `item_id` (or the named item when the ID is
/// unknown) in the current world.
fn walk_to_item(ic: &mut Interceptor, item_id: u32, name: &str) -> bool {
    if item_id != 0 {
        super::pathing::walk_to_vend(ic, None, Some(item_id))
    } else if !name.is_empty() {
        super::pathing::walk_to_vend(ic, Some(&name.to_lowercase()), None)
    } else {
        warn(ic, "I don't know which item to look for");
        false
    }
}

/// `5` -> `5 WL`, `-20` -> `20/WL`.
fn price(p: i32) -> String {
    match p.cmp(&0) {
        Ordering::Greater => format!("{p} WL"),
        Ordering::Less => format!("{}/WL", -p),
        Ordering::Equal => "?".to_string(),
    }
}

fn blocking_query(proxy: Option<String>, name: &str, order: Order) -> FetchResult {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "HTTP runtime error")?;
    rt.block_on(fetch(proxy, name, order))
}

async fn fetch(proxy: Option<String>, name: &str, order: Order) -> FetchResult {
    let mut builder = reqwest::Client::builder().timeout(TIMEOUT).user_agent(UA);
    if let Some(raw) = proxy {
        let parsed = crate::proxy::socks5::Socks5Proxy::parse(&raw).map_err(|_| "invalid SOCKS5 proxy")?;
        builder =
            builder.proxy(reqwest::Proxy::all(parsed.http_url()).map_err(|_| "invalid SOCKS5 proxy")?);
    }
    let client = builder.build().map_err(|_| "HTTP client error")?;

    // The page hands out the short-lived session the JSON API checks.
    let page = client
        .get(SITE)
        .header("accept", "text/html")
        .send()
        .await
        .map_err(|_| "could not reach gtmart.shop")?;
    if !page.status().is_success() {
        return Err("gtmart.shop returned an error");
    }
    let sid = session_cookie(&page, "gtm_sid").ok_or("gtmart.shop session missing")?;
    let html = page.text().await.map_err(|_| "could not read gtmart.shop")?;
    let token = extract_token(&html).ok_or("gtmart.shop session missing")?;

    let mut url = Url::parse(API).map_err(|_| "bad API URL")?;
    url.query_pairs_mut()
        .append_pair("name", name)
        .append_pair("order_by", order.code())
        .append_pair("limit", &LIMIT.to_string());

    let response = client
        .get(url)
        .header("accept", "application/json")
        .header("x-gtm-token", &token)
        .header("cookie", format!("gtm_sid={sid}"))
        .header("referer", SITE)
        .header("origin", ORIGIN)
        .send()
        .await
        .map_err(|_| "could not reach gtmart.shop")?;
    if response.status() == reqwest::StatusCode::FORBIDDEN {
        return Err("gtmart.shop rejected the request");
    }
    let response = response.error_for_status().map_err(|_| "gtmart.shop returned an error")?;
    let body = response.text().await.map_err(|_| "could not read the gtmart.shop response")?;
    serde_json::from_str(&body).map_err(|_| "unexpected response format")
}

/// Value of `Set-Cookie: name=...`.
fn session_cookie(response: &reqwest::Response, name: &str) -> Option<String> {
    let values = response.headers().get_all(reqwest::header::SET_COOKIE).iter().filter_map(|v| v.to_str().ok());
    cookie_value(values, name)
}

fn cookie_value<'a>(mut values: impl Iterator<Item = &'a str>, name: &str) -> Option<String> {
    values.find_map(|v| {
        let (key, value) = v.split(';').next()?.split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_string())
    })
}

/// The page embeds a short-lived token in its RSC payload, JSON-escaped:
/// `\"token\":\"<digits>.<hex>\"`. Strip the backslashes and take that value.
fn extract_token(html: &str) -> Option<String> {
    let clean: String = html.chars().filter(|&c| c != '\\').collect();
    let value = clean.split("\"token\":\"").nth(1)?.split('"').next()?;
    (value.len() >= 16 && value.contains('.') && value.chars().all(|c| c.is_ascii_hexdigit() || c == '.'))
        .then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"item":"Oven","itemId":952,"rarity":null,"rows":[
        {"world":"CROXVE","price":-5,"x":65,"y":29,"accessible":true,"updatedAt":1796101805},
        {"world":"9MXS","price":3,"x":40,"y":41,"accessible":false,"updatedAt":1795906513}
    ]}"#;

    #[test]
    fn parses_a_search_reply() {
        let reply: Reply = serde_json::from_str(SAMPLE).expect("sample must parse");
        assert_eq!(reply.item.as_deref(), Some("Oven"));
        assert_eq!(reply.item_id, Some(952));
        assert_eq!(reply.rows.len(), 2);
        assert_eq!(reply.rows[0].world, "CROXVE");
        assert!(!reply.rows[1].accessible);
        let search = Search::new("oven".into(), Order::Newest, reply);
        assert_eq!((search.item.as_str(), search.item_id, search.order), ("Oven", 952, Order::Newest));
    }

    #[test]
    fn missing_fields_default_and_ignore_extras() {
        let reply: Reply = serde_json::from_str(r#"{"rarity":88,"rows":[]}"#).expect("sparse JSON must parse");
        assert!(reply.item.is_none());
        assert!(reply.item_id.is_none());
        let search = Search::new("ghost".into(), Order::Cheapest, reply);
        assert_eq!((search.item.as_str(), search.item_id), ("ghost", 0));
    }

    #[test]
    fn formats_prices() {
        assert_eq!(price(5), "5 WL");
        assert_eq!(price(-20), "20/WL");
        assert_eq!(price(0), "?");
    }

    #[test]
    fn orders_cycle() {
        assert_eq!(Order::Cheapest.next(), Order::Dearest);
        assert_eq!(Order::Dearest.next(), Order::Newest);
        assert_eq!(Order::Newest.next(), Order::Cheapest);
    }

    #[test]
    fn pulls_the_token_out_of_the_page() {
        let html = r#"<script>self.__next_f.push([1,"{\"initialQuery\":\"\",\"token\":\"1796108309949.918b3de1a9f5735dbfcfa9d7735180d35958c836e9ab18a60419f606ee8c84d1\"}"])</script>"#;
        assert_eq!(
            extract_token(html).as_deref(),
            Some("1796108309949.918b3de1a9f5735dbfcfa9d7735180d35958c836e9ab18a60419f606ee8c84d1")
        );
        assert!(extract_token("no token here").is_none());
        // A plain 32-hex beacon token (no dot) is not the session token.
        assert!(extract_token(r#"token":"9ad7f96e7a4a42f48d8427df87094493"#).is_none());
    }

    #[test]
    fn reads_the_session_cookie() {
        let headers = ["gtm_sid=2e45c8c7fea6ece7d942c5590ada72cc; Path=/; HttpOnly", "other=1; Path=/"];
        assert_eq!(
            cookie_value(headers.into_iter(), "gtm_sid").as_deref(),
            Some("2e45c8c7fea6ece7d942c5590ada72cc")
        );
        assert!(cookie_value(headers.into_iter(), "nope").is_none());
    }
}
