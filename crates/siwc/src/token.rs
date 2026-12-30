//! The check of the ID token.

use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use base64::Engine as _;
use serde_json::Value;

use crate::{BASE64, now};

fn json(part: &str) -> Result<Value, &'static str> {
    let bytes = BASE64.decode(part).map_err(|_| "a part is not base64url")?;
    serde_json::from_slice(&bytes).map_err(|_| "a part is not JSON")
}

/// Checks the signature, the issuer, the audience, the expiry and the nonce. Returns
/// the claims. `keys` is a JWKS.
pub fn verify(
    token: &str,
    keys: &Value,
    issuer: &str,
    audience: &str,
    nonce: &str,
) -> Result<Value, &'static str> {
    let parts: Vec<&str> = token.split('.').collect();
    let [head, claims, signature] = parts[..] else {
        return Err("it does not have three parts");
    };
    let header = json(head)?;
    // The token must not choose how it is checked.
    if header["alg"] != "RS256" {
        return Err("it is not signed with RS256");
    }
    let mut keys = keys["keys"].as_array().into_iter().flatten();
    let key = keys.find(|key| key["kty"] == "RSA" && key["kid"] == header["kid"]);
    let key = key.ok_or("the provider has no such key")?;
    let number = |name: &str| {
        let text = key[name].as_str().unwrap_or_default();
        BASE64.decode(text).map_err(|_| "the key is broken")
    };
    let signature = BASE64
        .decode(signature)
        .map_err(|_| "a part is not base64url")?;
    let key = RsaPublicKeyComponents {
        n: number("n")?,
        e: number("e")?,
    };
    let signed = format!("{head}.{claims}");
    key.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
        .map_err(|_| "the signature is wrong")?;

    let claims = json(claims)?;
    let is_for_us = match &claims["aud"] {
        Value::Array(all) => all.iter().any(|one| one == audience),
        one => one == audience,
    };
    if claims["iss"] != issuer {
        return Err("it has the wrong issuer");
    }
    if !is_for_us {
        return Err("it is for another client");
    }
    if claims["exp"].as_u64().is_none_or(|exp| exp <= now()) {
        return Err("it has expired");
    }
    if claims["nonce"] != nonce {
        return Err("it is for another sign-in");
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::rsa::{KeyPair, KeySize};
    use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_SHA256};
    use serde_json::json;

    use super::*;

    #[test]
    fn each_check_can_fail() {
        let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
        let public = pair.public_key();
        let keys = json!({"keys": [{"kid": "k", "kty": "RSA",
            "n": BASE64.encode(public.modulus().big_endian_without_leading_zero()),
            "e": BASE64.encode(public.exponent().big_endian_without_leading_zero())}]});
        let encode = |value: &Value| BASE64.encode(value.to_string());
        let sign = |claims: &Value, alg: &str, kid: &str| {
            let head = json!({"alg": alg, "kid": kid});
            let text = format!("{}.{}", encode(&head), encode(claims));
            let mut signature = vec![0; pair.public_modulus_len()];
            let random = SystemRandom::new();
            pair.sign(&RSA_PKCS1_SHA256, &random, text.as_bytes(), &mut signature)
                .unwrap();
            format!("{text}.{}", BASE64.encode(signature))
        };
        let good = json!({"iss": "i", "aud": ["x", "c"], "exp": now() + 60, "nonce": "n"});
        let with = |name: &str, value: Value| {
            let mut claims = good.clone();
            claims[name] = value;
            claims
        };
        let check = |token: &str| verify(token, &keys, "i", "c", "n").map(drop);

        let token = sign(&good, "RS256", "k");
        assert_eq!(check(&token), Ok(()));
        let mut parts: Vec<&str> = token.split('.').collect();
        let other = encode(&with("sub", json!("somebody else")));
        parts[1] = &other;
        for (token, why) in [
            (parts.join("."), "the signature is wrong"),
            (sign(&good, "none", "k"), "not signed with RS256"),
            (sign(&good, "RS256", "z"), "no such key"),
            (sign(&with("iss", json!("j")), "RS256", "k"), "wrong issuer"),
            (
                sign(&with("aud", json!("d")), "RS256", "k"),
                "another client",
            ),
            (
                sign(&with("exp", json!(now() - 1)), "RS256", "k"),
                "expired",
            ),
            (
                sign(&with("nonce", json!("m")), "RS256", "k"),
                "another sign-in",
            ),
            ("a.b".to_string(), "three parts"),
        ] {
            let error = check(&token).unwrap_err();
            assert!(error.contains(why), "{why}: {error}");
        }
    }
}
