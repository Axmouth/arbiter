use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
};

use crate::responses::ApiResponse;
use chrono::{Duration, Utc};
use arbiter_core::{DEFAULT_TENANT_ID, UserRole};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Claims {
    pub sub: Uuid,
    pub role: String,
    /// The caller's tenant: `None` = system-wide (all tenants), `Some(t)` = tenant t.
    #[serde(default)]
    pub tenant_id: Option<Uuid>,
    pub exp: usize,
}

impl Claims {
    /// Tenant scope for list/get queries: `None` = system caller (all tenants).
    pub fn scope(&self) -> Option<Uuid> {
        self.tenant_id
    }

    /// The tenant a created resource belongs to (system callers create in the default).
    pub fn create_tenant(&self) -> Uuid {
        self.tenant_id.unwrap_or(DEFAULT_TENANT_ID)
    }

    /// The caller's level. A role this build does not know is treated as the lowest one,
    /// so an unreadable token can never grant more than read access.
    pub fn level(&self) -> UserRole {
        self.role.parse().unwrap_or(UserRole::Viewer)
    }

    /// Admins and operators may change things inside their scope; viewers may only read.
    pub fn can_write(&self) -> bool {
        matches!(self.level(), UserRole::Admin | UserRole::Operator)
    }

    pub fn is_admin(&self) -> bool {
        self.level() == UserRole::Admin
    }

    /// An admin that belongs to no tenant: the platform owner.
    pub fn is_system_admin(&self) -> bool {
        self.is_admin() && self.tenant_id.is_none()
    }

    /// Whether something owned by `tenant` lies inside the caller's scope. A system caller
    /// covers everything. A tenant caller covers only its own tenant, which excludes
    /// system-level things (`None`) such as system users.
    pub fn covers(&self, tenant: Option<Uuid>) -> bool {
        match self.tenant_id {
            None => true,
            Some(own) => tenant == Some(own),
        }
    }
}

pub struct AuthClaims(pub Claims);

#[derive(Clone)]
pub struct JwtKeys {
    pub encoding: EncodingKey,
    pub decoding: DecodingKey,
}

impl JwtKeys {
    pub fn from_secret(secret: &str) -> Self {
        Self {
            encoding: EncodingKey::from_secret(secret.as_bytes()),
            decoding: DecodingKey::from_secret(secret.as_bytes()),
        }
    }
}

pub fn encode_jwt(user_id: Uuid, role: &str, tenant_id: Option<Uuid>, keys: &JwtKeys) -> String {
    let exp = (Utc::now() + Duration::hours(12)).timestamp() as usize;

    let claims = Claims {
        sub: user_id,
        role: role.to_string(),
        tenant_id,
        exp,
    };

    encode(&Header::default(), &claims, &keys.encoding).expect("JWT encode failed")
}

/// Returns Ok(Claims) or Err(401)
pub fn decode_jwt(token: &str, keys: &JwtKeys) -> Result<Claims, ()> {
    decode::<Claims>(token, &keys.decoding, &Validation::default())
        .map(|data| data.claims)
        .map_err(|_| ())
}

impl<S> FromRequestParts<S> for AuthClaims
where
    S: Send + Sync,
{
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Claims>()
            .cloned()
            .map(AuthClaims)
            .ok_or(StatusCode::UNAUTHORIZED)
    }
}

/// Rejection shared by the level extractors: 401 without a session, 403 with one that
/// lacks the level. Both use the API's error envelope so clients can show the message.
fn reject(parts: &Parts, needed: &str) -> ApiResponse<()> {
    if parts.extensions.get::<Claims>().is_none() {
        return ApiResponse::error(
            StatusCode::UNAUTHORIZED,
            "Unauthorized",
            "This endpoint requires authorization",
        );
    }
    ApiResponse::error(StatusCode::FORBIDDEN, "forbidden", needed)
}

/// An admin of any scope. Handlers narrow further by scope where it matters.
pub struct AdminRequired(pub Claims);

impl<S> FromRequestParts<S> for AdminRequired
where
    S: Send + Sync,
{
    type Rejection = ApiResponse<()>;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Claims>() {
            Some(claims) if claims.is_admin() => Ok(AdminRequired(claims.clone())),
            _ => Err(reject(parts, "This action needs the admin role")),
        }
    }
}

/// An admin or operator: anyone allowed to change jobs, runs, secrets and connections
/// inside their scope. Scope itself is still checked by the handler.
pub struct WriterRequired(pub Claims);

impl<S> FromRequestParts<S> for WriterRequired
where
    S: Send + Sync,
{
    type Rejection = ApiResponse<()>;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Claims>() {
            Some(claims) if claims.can_write() => Ok(WriterRequired(claims.clone())),
            _ => Err(reject(parts, "This action needs the operator or admin role")),
        }
    }
}

/// The platform owner: an admin that belongs to no tenant. For actions that reach across
/// every tenant, such as runtime settings and pruning run history.
pub struct SystemAdminRequired(pub Claims);

impl<S> FromRequestParts<S> for SystemAdminRequired
where
    S: Send + Sync,
{
    type Rejection = ApiResponse<()>;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        match parts.extensions.get::<Claims>() {
            Some(claims) if claims.is_system_admin() => Ok(SystemAdminRequired(claims.clone())),
            _ => Err(reject(parts, "This action needs a system admin")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(role: &str, tenant_id: Option<Uuid>) -> Claims {
        Claims { sub: Uuid::new_v4(), role: role.to_string(), tenant_id, exp: 0 }
    }

    #[test]
    fn levels() {
        let tenant = Some(Uuid::new_v4());
        assert!(claims("admin", None).is_system_admin());
        assert!(!claims("admin", tenant).is_system_admin());
        assert!(claims("admin", tenant).is_admin());
        assert!(claims("operator", tenant).can_write());
        assert!(!claims("operator", None).is_admin());
        assert!(!claims("viewer", None).can_write());
    }

    #[test]
    fn unknown_role_is_read_only() {
        let c = claims("superuser", None);
        assert_eq!(c.level(), UserRole::Viewer);
        assert!(!c.can_write());
        assert!(!c.is_system_admin());
    }

    #[test]
    fn scope_cover() {
        let own = Uuid::new_v4();
        let other = Uuid::new_v4();
        let tenant_caller = claims("admin", Some(own));
        assert!(tenant_caller.covers(Some(own)));
        assert!(!tenant_caller.covers(Some(other)));
        // A system user is outside every tenant's scope.
        assert!(!tenant_caller.covers(None));
        let system_caller = claims("viewer", None);
        assert!(system_caller.covers(Some(own)));
        assert!(system_caller.covers(None));
    }
}
