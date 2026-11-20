// Moved from relay/spike/crypto/rust/src/keys.rs (RLY-2-1). Vectors: desktop/spike/crypto/vectors.json
// Key encoding shared with the browser.
//
// The browser can only import a private EC key as PKCS#8 or JWK, and JWK is the only form whose
// field layout is identical on both sides without an ASN.1 parser. So every key in the test
// vectors travels as JWK-style base64url coordinates.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use p256::{EncodedPoint, PublicKey, SecretKey};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrivateJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
    pub d: String,
}

#[derive(Debug)]
pub enum KeyError {
    Base64,
    Length,
    NotOnCurve,
    Curve,
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::Base64 => write!(f, "invalid base64url in key material"),
            KeyError::Length => write!(f, "key coordinate is not 32 bytes"),
            KeyError::NotOnCurve => write!(f, "public key is not a valid P-256 point"),
            KeyError::Curve => write!(f, "unsupported key type or curve"),
        }
    }
}

impl std::error::Error for KeyError {}

pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn unb64(s: &str) -> Result<Vec<u8>, KeyError> {
    URL_SAFE_NO_PAD.decode(s).map_err(|_| KeyError::Base64)
}

fn coord(s: &str) -> Result<[u8; 32], KeyError> {
    let raw = unb64(s)?;
    if raw.len() != 32 {
        return Err(KeyError::Length);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&raw);
    Ok(out)
}

pub fn public_to_jwk(pk: &PublicKey) -> PublicJwk {
    let point = pk.to_encoded_point(false);
    PublicJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: b64(point.x().expect("uncompressed point has x")),
        y: b64(point.y().expect("uncompressed point has y")),
    }
}

pub fn secret_to_jwk(sk: &SecretKey) -> PrivateJwk {
    let pub_jwk = public_to_jwk(&sk.public_key());
    PrivateJwk {
        kty: "EC".into(),
        crv: "P-256".into(),
        x: pub_jwk.x,
        y: pub_jwk.y,
        d: b64(&sk.to_bytes()),
    }
}

/// Rejects anything that is not a P-256 point. The curve arithmetic in p256 refuses points that
/// are not on the curve and the identity, so a malicious peer key cannot force a predictable
/// shared secret here.
pub fn jwk_to_public(jwk: &PublicJwk) -> Result<PublicKey, KeyError> {
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return Err(KeyError::Curve);
    }
    let x = coord(&jwk.x)?;
    let y = coord(&jwk.y)?;
    let point = EncodedPoint::from_affine_coordinates(&x.into(), &y.into(), false);
    Option::<PublicKey>::from(PublicKey::from_encoded_point(&point)).ok_or(KeyError::NotOnCurve)
}

pub fn jwk_to_secret(jwk: &PrivateJwk) -> Result<SecretKey, KeyError> {
    if jwk.kty != "EC" || jwk.crv != "P-256" {
        return Err(KeyError::Curve);
    }
    let d = coord(&jwk.d)?;
    SecretKey::from_slice(&d).map_err(|_| KeyError::Length)
}

pub fn public_sec1(pk: &PublicKey) -> Vec<u8> {
    pk.to_encoded_point(false).as_bytes().to_vec()
}
