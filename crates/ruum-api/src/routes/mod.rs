//! One router per area. The handler names are the `operationId`s of `contracts/openapi.yaml`
//! in snake_case.

pub mod admin;
pub mod agents;
pub mod apps;
pub mod audit;
pub mod auth;
pub mod blobs;
pub mod changes;
pub mod databases;
pub mod issues;
pub mod nodes;
pub mod projects;
pub mod search;
pub mod sharing;
pub mod system;
pub mod tags;
pub mod templates;
pub mod tenants;
pub mod versions;

#[cfg(test)]
mod tests;
