use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

const CLOCK_TOLERANCE_SECONDS: u64 = 60;
const NAME_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Invalid,
    ClockSkew,
    BodyMismatch,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Proof {
    pub key_thumbprint: String,
    pub proof_id: Uuid,
}

pub struct SignedRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub body: &'a [u8],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    typ: String,
    alg: String,
    jwk: PublicKey,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicKey {
    kty: String,
    crv: String,
    x: String,
    y: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestClaims {
    htm: String,
    htu: String,
    iat: i64,
    jti: Uuid,
    body_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkClaims {
    aud: String,
    iat: i64,
    new_key_thumbprint: String,
}

fn sha256(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, bytes))
}

fn decoded<T: DeserializeOwned>(part: &str) -> Option<T> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
}

fn is_digest(value: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(value)
        .is_ok_and(|bytes| bytes.len() == 32)
}

pub fn is_thumbprint(value: &str) -> bool {
    is_digest(value)
}

pub fn is_device_name(name: &str) -> bool {
    (1..=NAME_LIMIT).contains(&name.chars().count())
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

fn in_time(issued_at: i64, now: i64) -> bool {
    issued_at.abs_diff(now) <= CLOCK_TOLERANCE_SECONDS
}

fn signed<T: DeserializeOwned>(token: &str, kind: &str) -> Option<(String, T)> {
    let (message, signature) = token.rsplit_once('.')?;
    let (header, claims) = message.split_once('.')?;
    let Header { typ, alg, jwk } = decoded(header)?;
    if typ != kind || alg != "ES256" || jwk.kty != "EC" || jwk.crv != "P-256" {
        return None;
    }
    if !is_digest(&jwk.x) || !is_digest(&jwk.y) {
        return None;
    }
    let point = |value: &str| URL_SAFE_NO_PAD.decode(value).ok();
    let key = [vec![4], point(&jwk.x)?, point(&jwk.y)?].concat();
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
        .verify(message.as_bytes(), &point(signature)?)
        .ok()?;
    let canonical = format!(
        r#"{{"crv":"P-256","kty":"EC","x":"{}","y":"{}"}}"#,
        jwk.x, jwk.y
    );
    Some((sha256(canonical.as_bytes()), decoded(claims)?))
}

pub fn verify_request(
    token: &str,
    request: &SignedRequest<'_>,
    now: i64,
) -> Result<Proof, Refused> {
    let (key_thumbprint, claims): (_, RequestClaims) =
        signed(token, "dpop+jwt").ok_or(Refused::Invalid)?;
    if claims.htm != request.method || claims.htu != request.url {
        return Err(Refused::Invalid);
    }
    if !in_time(claims.iat, now) {
        return Err(Refused::ClockSkew);
    }
    if claims.body_sha256 != sha256(request.body) {
        return Err(Refused::BodyMismatch);
    }
    Ok(Proof {
        key_thumbprint,
        proof_id: claims.jti,
    })
}

pub fn verify_link(token: &str, audience: &str, new_key: &str, now: i64) -> Option<String> {
    let (old_key, claims): (_, LinkClaims) = signed(token, "adk-link+jwt")?;
    (claims.aud == audience
        && claims.new_key_thumbprint == new_key
        && old_key != new_key
        && in_time(claims.iat, now))
    .then_some(old_key)
}

#[cfg(test)]
mod tests;
