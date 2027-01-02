-- A rollback to an always-on version goes through also while another app of the space has the place
-- (card ALWAYSON2, LR-5c, `ruum_core::apps::limits::AlwaysOnPlaces`). Then the app waits behind that one: this
-- column of its live deployment says since when. Without it the older app would take the place.
-- NULL: the app does not wait behind another one, and its age counts.
--
-- Expand only (design 12.7, decision 42): a nullable column without a default, so no row is
-- rewritten. The previous release does not read it, and its releases leave it NULL.
-- The change is short; it must not wait behind a long transaction, because others then wait behind it.
set local lock_timeout = '10s';
alter table app_deployments add column always_on_waits_since timestamptz;
