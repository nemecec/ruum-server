//! Former app addresses of a tenant (card ADDR-1; the person's decision of 2026-12-05, item 1;
//! `docs/STEP3.md` "Host names and slugs").
//!
//! An app address is `<app slug>.<tenant slug>.<apps domain>`, so it belongs to one tenant.
//! When an app is deleted for good, its slug becomes a **former address** of the tenant
//! (`retired_app_slugs`, kind `app`). Two things can happen to it:
//!
//! - A person of the tenant gives it to a new app (`createApp` with `reuse_retired_address`,
//!   in [`super::AppService::create_reporting`]): old links and bookmarks then open the new app.
//! - A person shows a small "moved" page at it that links to another app of the tenant
//!   ([`AppService::set_moved_from`], `setAppMovedFrom`). The gateway serves the page without
//!   starting any sandbox; it lasts until the slug is given again or a person removes it, and
//!   it shows nothing while the target is in the trash or gone.
//!
//! Rules (the permission table of `docs/STEP3.md`, and the decision that a person chooses):
//!
//! - Both operations here are for people only (`403 user_required` for agents and share
//!   links) who are members, admins or owners of the tenant (a guest gets `403`).
//! - `listRetiredAppAddresses` names the deleted app that had an address (when recorded), and
//!   names the target app's ID only to a caller who can see that app; its address is public.
//! - `setAppMovedFrom` needs `manage` on the target app. It adds and removes addresses one by
//!   one (never a whole list, so a stale editor ends no page it does not name). A former
//!   address whose page links to another app is `409` (hint `moved_elsewhere`): remove it there
//!   first.
//! - Another tenant's former addresses are never visible and never in the way.

use super::{AppService, Urls, refuse_share_link};
use crate::actor::Context;
use crate::authz::{self, Role};
use crate::error::{ApiError, Error, ErrorCode, Result};
use crate::ids::NodeId;
use crate::paging::{Page, PageRequest};
use crate::tenants::MemberRole;
use serde::Serialize;

/// `RetiredAppAddress`: one former address of the tenant.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RetiredAddress {
    pub slug: String,
    /// The address: `https://<slug>.<tenant slug>.<apps domain>`.
    pub url: String,
    /// The name of the deleted app that had the address, when recorded.
    pub used_by_name: Option<String>,
    /// The "moved" page, when the tenant shows one.
    pub moved_to: Option<MovedTo>,
}

/// `RetiredAppAddress.moved_to`: where the "moved" page links.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MovedTo {
    /// The target app; `null` when the caller cannot see it.
    pub app_id: Option<NodeId>,
    /// The address the page links to.
    pub url: String,
}

/// `AppMovedFrom`: the former addresses whose "moved" page links to one app.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MovedFrom {
    pub app_id: NodeId,
    pub moved_from: Vec<MovedFromAddress>,
}

/// One item of `AppMovedFrom.moved_from`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MovedFromAddress {
    pub slug: String,
    pub url: String,
}

impl AppService {
    /// A person who is a member, admin or owner of the tenant (see the module docs).
    async fn require_member_person(&self, ctx: &Context) -> Result<()> {
        refuse_share_link(ctx)?;
        let user = crate::actor::require_user_actor(ctx)?;
        let role = self.deps.tenants.role_of(ctx.tenant, user).await?;
        if matches!(
            role,
            Some(MemberRole::Member | MemberRole::Admin | MemberRole::Owner)
        ) {
            Ok(())
        } else {
            Err(Error::Api(
                ApiError::new(
                    ErrorCode::PermissionDenied,
                    "only a member of the space can manage its former app addresses",
                )
                .with_hint("ask a member of the space"),
            ))
        }
    }

    /// The address of `app_slug` in the tenant (the tenant has a slug once it had an app).
    async fn address_urls(&self, ctx: &Context) -> Result<Option<Urls>> {
        Ok(self
            .deps
            .store
            .tenant_settings(ctx.tenant)
            .await?
            .map(|t| Urls {
                domain: self.deps.config.apps_domain.clone(),
                tenant_slug: t.slug,
                app_slug: String::new(),
            }))
    }

    /// `listRetiredAppAddresses`: the former addresses of the tenant, by slug.
    pub async fn list_retired_addresses(
        &self,
        ctx: &Context,
        page: PageRequest,
    ) -> Result<Page<RetiredAddress>> {
        self.require_member_person(ctx).await?;
        let Some(base) = self.address_urls(ctx).await? else {
            return Ok(Page::empty());
        };
        let rows = self.deps.store.list_retired_slugs(ctx.tenant, page).await?;
        let mut items = Vec::with_capacity(rows.items.len());
        for r in rows.items {
            let moved_to = match r.moved_to {
                Some(target) => self.moved_to(ctx, &base, target).await?,
                None => None,
            };
            items.push(RetiredAddress {
                url: base.with_app(&r.slug).live(),
                slug: r.slug,
                used_by_name: r.app_name,
                moved_to,
            });
        }
        Ok(Page {
            items,
            next_cursor: rows.next_cursor,
        })
    }

    /// Where a "moved" page links: the target's address, and its ID only when the caller sees
    /// it. `None` when the target has no app row (the gateway shows no page then either).
    async fn moved_to(
        &self,
        ctx: &Context,
        base: &Urls,
        target: NodeId,
    ) -> Result<Option<MovedTo>> {
        let Some(row) = self.deps.store.get_app(ctx.tenant, target).await? else {
            return Ok(None);
        };
        let app_id = match self.deps.nodes.get(ctx, target).await {
            Ok(_) => Some(target),
            Err(Error::Api(e)) if e.code == ErrorCode::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Some(MovedTo {
            app_id,
            url: base.with_app(&row.slug).live(),
        }))
    }

    /// `setAppMovedFrom`: adds and removes former addresses that show a "moved" page linking to
    /// the app `id` (atomic per address; see [`super::store::AppStore::set_moved_from`]). The
    /// answer is the app's whole list. `audit`: the log and the entry (action and client) of
    /// the change; the target and `data.added` / `data.removed` are added here, and the store
    /// records it in one unit with the change.
    pub async fn set_moved_from(
        &self,
        ctx: &Context,
        id: NodeId,
        change: super::store::MovedChange,
        audit: (&dyn crate::audit::AuditLog, crate::audit::NewAuditEntry),
    ) -> Result<MovedFrom> {
        refuse_share_link(ctx)?;
        crate::actor::require_user_actor(ctx)?;
        self.app_node(ctx, id).await?;
        authz::require(&*self.deps.authz, &*self.deps.nodes, ctx, id, Role::Manage).await?;
        self.require_member_person(ctx).await?;
        let (added, removed) = change.checked()?;
        let (log, entry) = audit;
        let entry = entry
            .target("node", id)
            .data(serde_json::json!({ "added": added, "removed": removed }));
        let set = self
            .deps
            .store
            .set_moved_from(ctx, id, &change, log, entry)
            .await?;
        let base = self.address_urls(ctx).await?;
        Ok(MovedFrom {
            app_id: id,
            moved_from: set
                .into_iter()
                .map(|slug| MovedFromAddress {
                    url: base
                        .as_ref()
                        .map(|b| b.with_app(&slug).live())
                        .unwrap_or_default(),
                    slug,
                })
                .collect(),
        })
    }
}

impl Urls {
    /// The same tenant and domain with another app slug.
    fn with_app(&self, app_slug: &str) -> Urls {
        Urls {
            domain: self.domain.clone(),
            tenant_slug: self.tenant_slug.clone(),
            app_slug: app_slug.to_string(),
        }
    }
}
