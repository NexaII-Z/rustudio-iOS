//! Game passes and developer products for the MCP tools: list, create and
//! change, with the signed-in Roblox account's session (the cookie and its
//! CSRF token, as the asset uploads use).
//!
//! The endpoints are Roblox Open Cloud's (create.roblox.com/docs/cloud/
//! reference/features/game-passes and .../developer-products), which accept
//! the account's cookie as well as API keys:
//!
//! * `POST   /game-passes/v1/universes/{u}/game-passes`            (multipart)
//! * `PATCH  /game-passes/v1/universes/{u}/game-passes/{id}`       (multipart)
//! * `GET    /game-passes/v1/universes/{u}/game-passes/creator`
//! * `GET    /game-passes/v1/universes/{u}/game-passes/{id}/creator`
//! * `POST   /developer-products/v2/universes/{u}/developer-products`
//! * `PATCH  /developer-products/v2/universes/{u}/developer-products/{id}`
//! * `GET    /developer-products/v2/universes/{u}/developer-products/creator`
//! * `GET    /developer-products/v2/universes/{u}/developer-products/{id}/creator`
//!
//! Each property goes as its own multipart form field (a JSON body fails
//! with 415). A PATCH answers 204 with no body, and Roblox documents that a
//! change that was not applied can still answer success, so an update reads
//! the item back and returns that.

use rustudio_account::session::Session;
use serde_json::{json, Value as J};

const BASE: &str = "https://apis.roblox.com";
/// An icon's size limit.
pub const MAX_IMAGE: usize = 5 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    GamePass,
    DevProduct,
}

impl Kind {
    fn collection(self, universe: u64) -> String {
        match self {
            Kind::GamePass => format!("{BASE}/game-passes/v1/universes/{universe}/game-passes"),
            Kind::DevProduct => format!("{BASE}/developer-products/v2/universes/{universe}/developer-products"),
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Kind::GamePass => "game pass",
            Kind::DevProduct => "developer product",
        }
    }
}

/// An icon file to send.
pub struct Image {
    pub filename: String,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

/// What to create or change. A field that is `None` is not sent (on a
/// change it stays as it is).
pub struct Spec {
    pub kind: Kind,
    pub universe: u64,
    /// The game pass / product id; `None` creates.
    pub id: Option<u64>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub price: Option<u64>,
    pub for_sale: Option<bool>,
    /// Game passes only.
    pub regional_pricing: Option<bool>,
    pub managed_pricing: Option<bool>,
    pub image: Option<Image>,
}

/// An image file's bytes and mime type from its extension.
pub fn read_image(path: &std::path::Path) -> Result<Image, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        _ => return Err(format!("{}: the icon must be a .png or .jpg file", path.display())),
    };
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > MAX_IMAGE {
        return Err(format!("{}: the icon is {} KB; the limit is 5 MB", path.display(), bytes.len() / 1024));
    }
    let filename = path.file_name().and_then(|n| n.to_str()).unwrap_or("icon").replace(['"', '\r', '\n'], "_");
    Ok(Image { filename, mime, bytes })
}

/// A `multipart/form-data` body: `fields` as plain parts, then the file.
fn multipart(fields: &[(&str, String)], file: Option<(&str, &Image)>) -> (String, Vec<u8>) {
    let mut boundary = String::from("----rustudio-monetization-4be1");
    if let Some((_, img)) = file {
        while img.bytes.windows(boundary.len()).any(|w| w == boundary.as_bytes()) {
            boundary.push('x');
        }
    }
    let mut body = Vec::new();
    for (k, v) in fields {
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes());
    }
    if let Some((field, img)) = file {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                img.filename, img.mime
            )
            .as_bytes(),
        );
        body.extend_from_slice(&img.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// What Roblox said, short, with a hint for the usual refusals.
fn failure(what: &str, status: u16, text: &str) -> String {
    let said = serde_json::from_str::<J>(text)
        .ok()
        .and_then(|v| {
            let msg = v.get("errorMessage").or_else(|| v.get("message")).and_then(|m| m.as_str())?.to_string();
            let hint = v.get("hint").and_then(|h| h.as_str()).map(|h| format!(" ({h})")).unwrap_or_default();
            let field = v.get("field").and_then(|f| f.as_str()).map(|f| format!(" [field {f}]")).unwrap_or_default();
            Some(format!("{msg}{hint}{field}"))
        })
        .unwrap_or_else(|| text.chars().take(400).collect());
    let why = match status {
        401 => " The signed-in session was refused: sign in again from the account button.",
        403 => " The signed-in account may not manage this experience (it must be the owner, or have the group's permission), or Roblox needs the account to verify itself first.",
        404 => " Check the universe id (an experience's universe id is not its place id) and the item id.",
        429 => " Roblox is rate limiting: wait a few seconds and try again.",
        _ => "",
    };
    format!("{what} failed: HTTP {status}: {said}.{why}")
}

fn percent(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn get_json(session: &Session, what: &str, url: &str) -> Result<J, String> {
    let (status, text) = session.get(url).map_err(|e| format!("{what} failed: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(failure(what, status, &text));
    }
    serde_json::from_str(&text).map_err(|e| format!("{what}: Roblox's answer wasn't JSON ({e}): {}", text.chars().take(200).collect::<String>()))
}

/// One page of a universe's game passes or developer products.
pub fn list(session: &Session, kind: Kind, universe: u64, page_token: Option<&str>, for_sale: Option<bool>) -> Result<J, String> {
    let mut query = Vec::new();
    if let Some(t) = page_token.filter(|t| !t.is_empty()) {
        query.push(format!("pageToken={}", percent(t)));
    }
    if let (Kind::DevProduct, Some(sale)) = (kind, for_sale) {
        query.push(format!("isForSale={sale}"));
    }
    let q = if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) };
    let url = format!("{}/creator{q}", kind.collection(universe));
    let mut v = get_json(session, &format!("Listing {}s", kind.noun()), &url)?;
    if let Some(next) = v.get("nextPageToken").and_then(|t| t.as_str()).filter(|t| !t.is_empty()).map(String::from) {
        v["next_page_token"] = json!(next);
    }
    Ok(v)
}

/// Creates (no id) or changes (an id) an item and returns what Roblox has.
pub fn save(session: &Session, spec: &Spec) -> Result<J, String> {
    let kind = spec.kind;
    let mut fields: Vec<(&str, String)> = Vec::new();
    if let Some(v) = &spec.name {
        fields.push(("name", v.clone()));
    }
    if let Some(v) = &spec.description {
        fields.push(("description", v.clone()));
    }
    if let Some(v) = spec.for_sale {
        fields.push(("isForSale", v.to_string()));
    }
    if let Some(v) = spec.price {
        fields.push(("price", v.to_string()));
    }
    if kind == Kind::GamePass {
        if let Some(v) = spec.regional_pricing {
            fields.push(("isRegionalPricingEnabled", v.to_string()));
        }
    }
    if let Some(v) = spec.managed_pricing {
        fields.push(("isManagedPricingEnabled", v.to_string()));
    }
    // The icon's field: a game pass change names it `file`, the rest `imageFile`.
    let image_field = if kind == Kind::GamePass && spec.id.is_some() { "file" } else { "imageFile" };
    let (content_type, body) = multipart(&fields, spec.image.as_ref().map(|i| (image_field, i)));
    let (method, url, what) = match spec.id {
        None => ("POST", kind.collection(spec.universe), format!("Creating the {}", kind.noun())),
        Some(id) => ("PATCH", format!("{}/{id}", kind.collection(spec.universe)), format!("Changing the {} {id}", kind.noun())),
    };
    let (status, text) = session.send_csrf(method, &url, &content_type, &body).map_err(|e| format!("{what} failed: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(failure(&what, status, &text));
    }
    match spec.id {
        None => {
            let created: J = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
            // The creator view has the pass's price and for-sale state, which the answer may leave out.
            let id = created.get("gamePassId").or_else(|| created.get("productId")).and_then(|v| v.as_u64());
            let Some(id) = id else { return Ok(created) };
            let mut out = get_json(session, "Reading it back", &format!("{}/{id}/creator", kind.collection(spec.universe))).unwrap_or(created);
            out["created"] = json!(true);
            Ok(out)
        }
        Some(id) => {
            let mut out = get_json(session, "Reading it back", &format!("{}/{id}/creator", kind.collection(spec.universe)))
                .map_err(|e| format!("The change was sent (HTTP {status}) but reading the {} back failed: {e}", kind.noun()))?;
            out["updated"] = json!(true);
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_has_each_field_and_the_file() {
        let img = Image { filename: "a.png".into(), mime: "image/png", bytes: vec![1, 2, 3] };
        let (ct, body) = multipart(&[("name", "VIP".into()), ("price", "99".into())], Some(("imageFile", &img)));
        let boundary = ct.strip_prefix("multipart/form-data; boundary=").unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"name\"\r\n\r\nVIP\r\n"));
        assert!(text.contains("name=\"price\"\r\n\r\n99\r\n"));
        assert!(text.contains("name=\"imageFile\"; filename=\"a.png\"\r\nContent-Type: image/png"));
        assert!(text.ends_with(&format!("--{boundary}--\r\n")));
    }

    #[test]
    fn collections_and_percent() {
        assert_eq!(Kind::GamePass.collection(5), "https://apis.roblox.com/game-passes/v1/universes/5/game-passes");
        assert_eq!(Kind::DevProduct.collection(5), "https://apis.roblox.com/developer-products/v2/universes/5/developer-products");
        assert_eq!(percent("a b/c="), "a%20b%2Fc%3D");
    }

    #[test]
    fn failures_carry_roblox_text_and_a_hint() {
        let m = failure("Creating the game pass", 403, r#"{"errorCode":"UnauthorizedUniverseAccess","errorMessage":"No access","field":"universeId"}"#);
        assert!(m.contains("HTTP 403") && m.contains("No access") && m.contains("[field universeId]") && m.contains("owner"));
    }
}
