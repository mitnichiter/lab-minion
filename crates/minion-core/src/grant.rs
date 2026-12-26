use crate::{CoreError, GRANT_ISSUER, MAX_GRANT_TTL_SECS};
use chrono::Utc;
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
    #[serde(rename = "telemetry:read")]
    TelemetryRead,
    #[serde(rename = "screen:view")]
    ScreenView,
    #[serde(rename = "session:lock")]
    SessionLock,
    #[serde(rename = "policy:write")]
    PolicyWrite,
    #[serde(rename = "audit:read")]
    AuditRead,
}

impl Scope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TelemetryRead => "telemetry:read",
            Self::ScreenView => "screen:view",
            Self::SessionLock => "session:lock",
            Self::PolicyWrite => "policy:write",
            Self::AuditRead => "audit:read",
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Scope {
    type Err = CoreError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "telemetry:read" => Ok(Self::TelemetryRead),
            "screen:view" => Ok(Self::ScreenView),
            "session:lock" => Ok(Self::SessionLock),
            "policy:write" => Ok(Self::PolicyWrite),
            "audit:read" => Ok(Self::AuditRead),
            _ => Err(CoreError::Forbidden),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlClaims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub iat: usize,
    pub exp: usize,
    pub jti: String,
    pub scopes: Vec<Scope>,
}

pub fn issue_control_grant(
    secret: &[u8],
    device_id: Uuid,
    actor: &str,
    scopes: Vec<Scope>,
    ttl_secs: u64,
) -> Result<String, CoreError> {
    if secret.len() != 32
        || device_id.is_nil()
        || actor.trim().is_empty()
        || actor.len() > 256
        || scopes.is_empty()
        || ttl_secs == 0
        || ttl_secs > MAX_GRANT_TTL_SECS
    {
        return Err(CoreError::InvalidGrant);
    }
    let now = Utc::now().timestamp().max(0) as usize;
    let claims = ControlClaims {
        iss: GRANT_ISSUER.into(),
        sub: actor.into(),
        aud: device_id.to_string(),
        iat: now,
        exp: now + ttl_secs as usize,
        jti: Uuid::new_v4().to_string(),
        scopes,
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret),
    )
    .map_err(|_| CoreError::InvalidGrant)
}

pub fn verify_control_grant(
    secret: &[u8],
    token: &str,
    device_id: Uuid,
    scope: Scope,
) -> Result<ControlClaims, CoreError> {
    if secret.len() != 32 || token.len() > 8192 {
        return Err(CoreError::InvalidGrant);
    }
    let mut validation = Validation::new(Algorithm::HS256);
    validation.set_audience(&[device_id.to_string()]);
    validation.set_issuer(&[GRANT_ISSUER]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 0;
    let claims = decode::<ControlClaims>(token, &DecodingKey::from_secret(secret), &validation)
        .map_err(|_| CoreError::InvalidGrant)?
        .claims;
    let now = Utc::now().timestamp().max(0) as usize;
    if claims.iat > now + 30
        || claims.exp <= now
        || claims.exp <= claims.iat
        || claims.exp - claims.iat > MAX_GRANT_TTL_SECS as usize
        || claims.sub.trim().is_empty()
        || claims.sub.len() > 256
        || Uuid::parse_str(&claims.jti).is_err()
    {
        return Err(CoreError::InvalidGrant);
    }
    if !claims.scopes.contains(&scope) {
        return Err(CoreError::Forbidden);
    }
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token_with(claims: &ControlClaims, secret: &[u8]) -> String {
        encode(
            &Header::new(Algorithm::HS256),
            claims,
            &EncodingKey::from_secret(secret),
        )
        .unwrap()
    }

    #[test]
    fn device_and_scope_boundaries_are_enforced() {
        let secret = [42; 32];
        let device = Uuid::new_v4();
        let token = issue_control_grant(
            &secret,
            device,
            "instructor",
            vec![Scope::TelemetryRead],
            60,
        )
        .unwrap();
        assert!(verify_control_grant(&secret, &token, device, Scope::TelemetryRead).is_ok());
        assert!(matches!(
            verify_control_grant(&secret, &token, device, Scope::SessionLock),
            Err(CoreError::Forbidden)
        ));
        assert!(
            verify_control_grant(&secret, &token, Uuid::new_v4(), Scope::TelemetryRead).is_err()
        );
        assert!(verify_control_grant(&[43; 32], &token, device, Scope::TelemetryRead).is_err());
    }

    #[test]
    fn rejects_expired_future_and_excessive_lifetime_grants() {
        let secret = [7; 32];
        let device = Uuid::new_v4();
        let token = issue_control_grant(&secret, device, "instructor", vec![Scope::ScreenView], 60)
            .unwrap();
        let claims = verify_control_grant(&secret, &token, device, Scope::ScreenView).unwrap();
        let mut expired = claims.clone();
        expired.iat -= 120;
        expired.exp -= 120;
        assert!(verify_control_grant(
            &secret,
            &token_with(&expired, &secret),
            device,
            Scope::ScreenView
        )
        .is_err());
        let mut future = claims.clone();
        future.iat += 61;
        future.exp += 61;
        assert!(verify_control_grant(
            &secret,
            &token_with(&future, &secret),
            device,
            Scope::ScreenView
        )
        .is_err());
        let mut overlong = claims;
        overlong.exp = overlong.iat + 3601;
        assert!(verify_control_grant(
            &secret,
            &token_with(&overlong, &secret),
            device,
            Scope::ScreenView
        )
        .is_err());
    }
}
