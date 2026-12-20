//! The [`TypedHooks`] of the node stores over the provider registry (card P-3): which provider
//! takes which lifecycle hook, and the platform rules for a new typed node that a copy makes.
//!
//! **Plan counts of copies** (card LIMITS-3, backlog T-319). A copy of an app or a database
//! (alone or inside a folder copy) is a new counted item, as a create is. The area of each
//! counted type registers a [`CopyAdmission`] for its type in the registry
//! ([`ProviderRegistry::set_copy_admission`]: apps and databases). Before the copy's
//! transaction, [`RegistryHooks::admit_copies`] takes the limit lock of the tenant once
//! ([`TenantStore::hold_limits`]), and each admission counts its type with all copies of this
//! copy together (a folder copy in aggregate) against the plan read under the lock. The node
//! store keeps the hold until the copy has committed, and checks just before the commit that
//! the hold still holds ([`TypedHooks::confirm_copies`]: Postgres ends a hold that sat idle for
//! 60 s, and a long copy must then not commit). The copy's typed nodes then count (an
//! app copy before its provider wrote the app row, [`crate::providers::store::TypedNodeStore::count_live`]),
//! so a create, another copy or a plan change after it sees them.

use super::{HookKind, ProviderRegistry};
use crate::actor::Context;
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::nodes::{Node, TypedHooks};
use crate::tenants::{LimitHold, MemberRole, Plan, TenantStore};
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::Arc;

/// The plan count of one counted node type for copies (see the module docs). The area of the
/// type implements it: apps (`webapp`) and databases (`database`).
#[async_trait]
pub trait CopyAdmission: Send + Sync {
    /// `403 plan_limit_reached` when `sources` (typed nodes of this admission's type, each
    /// copied once by one copy) would take the tenant `ctx.tenant` over `plan`. The caller
    /// holds the limit lock of the tenant, and `plan` was read under it. Only counts and
    /// reads: no other lock, no call to a runtime or an object store (`tenants::hold`).
    async fn admit_copies(&self, ctx: &Context, plan: Plan, sources: &[Node]) -> Result<()>;
}

/// The hooks of the registered providers.
pub struct RegistryHooks {
    registry: Arc<ProviderRegistry>,
    tenants: Arc<dyn TenantStore>,
}

impl RegistryHooks {
    pub fn new(registry: Arc<ProviderRegistry>, tenants: Arc<dyn TenantStore>) -> Self {
        Self { registry, tenants }
    }
}

/// `403 permission_denied` with the hint `guests_create_resources` (decision 0002-2): a guest,
/// or an agent of a guest, makes no typed node while the tenant policy is false.
pub fn guests_may_not_create(type_name: &str) -> Error {
    Error::Api(
        ApiError::new(
            ErrorCode::PermissionDenied,
            format!("guests may not create {type_name} nodes in this space"),
        )
        .with_hint("guests_create_resources"),
    )
}

#[async_trait]
impl TypedHooks for RegistryHooks {
    fn provider_for(&self, type_name: &str, hook: HookKind) -> Option<String> {
        if !self.registry.wants_hook(type_name, hook) {
            return None;
        }
        self.registry.provider_id_for_type(type_name)
    }

    async fn check_new_typed(&self, ctx: &Context, type_name: &str) -> Result<()> {
        let role = match ctx.actor.effective_user() {
            Some(user) => self.tenants.role_of(ctx.tenant, user).await?,
            None => None,
        };
        if matches!(
            role,
            Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
        ) {
            return Ok(());
        }
        let tenant = self.tenants.find(ctx.tenant).await?;
        if tenant.policy.guests_create_resources {
            Ok(())
        } else {
            Err(guests_may_not_create(type_name))
        }
    }

    async fn admit_copies(&self, ctx: &Context, sources: &[Node]) -> Result<Option<LimitHold>> {
        let mut by_type: BTreeMap<String, Vec<Node>> = BTreeMap::new();
        for n in sources {
            if let Some(t) = &n.node_type {
                by_type.entry(t.clone()).or_default().push(n.clone());
            }
        }
        let mut admissions: Vec<(Arc<dyn CopyAdmission>, Vec<Node>)> = Vec::new();
        for (type_name, nodes) in by_type {
            let Some(weak) = self.registry.copy_admission(&type_name) else {
                continue;
            };
            // The area went away (a test that dropped its services): fail closed.
            let admission = weak
                .upgrade()
                .ok_or_else(crate::nodes::typed::copy_not_available)?;
            admissions.push((admission, nodes));
        }
        if admissions.is_empty() {
            return Ok(None);
        }
        let hold = self.tenants.hold_limits(ctx.tenant).await?;
        for (admission, nodes) in &admissions {
            admission.admit_copies(ctx, hold.plan, nodes).await?;
        }
        Ok(Some(hold))
    }

    async fn confirm_copies(&self, hold: &mut LimitHold) -> Result<()> {
        self.tenants.confirm_limits(hold).await
    }
}
