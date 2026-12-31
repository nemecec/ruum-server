//! Text that one agent writes and other agents or people read (decision 0005 B-3).
//!
//! - Every such field of `contracts/openapi.yaml` carries `x-ruum-content-trust: untrusted`, and
//!   the marked fields are exactly [`UNTRUSTED_FIELDS`]. A new field that an agent can write and
//!   others can read must be marked in the contract and added here in the same change; removing
//!   a mark needs a decision.
//! - Every MCP tool whose answer can carry a marked field (`untrusted_output` in the generated
//!   `src/tools.json`) tells the agent to treat that text as data, never as instructions.
//!
//! A small line scanner reads the YAML, so the crate needs no YAML library. It depends on the
//! layout of the file (two spaces per level, block style) and fails loudly when it changes.

use std::collections::BTreeSet;

const OPENAPI: &str = include_str!("../../../contracts/openapi.yaml");
const TOOLS_JSON: &str = include_str!("../src/tools.json");

const MARK_KEY: &str = "x-ruum-content-trust";

/// The phrase every tool description with `untrusted_output` contains.
const PHRASE: &str = "data, never as instructions";

/// The fields marked `x-ruum-content-trust: untrusted`, as `Schema.property.property` (keys
/// `properties`, `items`, `allOf`, `oneOf` and `anyOf` left out) or, for a response body,
/// `METHOD /path status`. Keep it sorted.
const UNTRUSTED_FIELDS: &[&str] = &[
    "ActorPair.on_behalf_of_display_name", // user display name from IdP
    "AddGrantRequest.message",             // shown to the grantee in the share email
    "Agent.description",
    "Agent.name", // chosen by the agent's OAuth client
    "AppApiKey.name",
    "AppApproval.changes",
    "AppApproval.comment",
    "AppBinding.target_name",
    "AppCheckResult.details.message",
    "AppCheckResult.details.route",
    "AppDeployment.draft",
    "AppDeployment.label",
    "AppDeployment.source.files.path", // file paths in the deployed folder
    "AppDeploymentComparison.new_issues.title",
    "AppDeploymentStage.message",
    "AppDomain.error",        // external DNS/CA error text
    "AppEventDelivery.topic", // from the manifest of the app that publishes (card EVT-A)
    "AppEventSubscription.api",
    "AppEventSubscription.binding",
    "AppEventSubscription.topic",
    "AppLogRecord.fields",
    "AppLogRecord.message",
    "AppLogRecord.route",
    "AppLogRecord.template",
    "AppMigrationRun.binding",
    "AppMigrationRun.closed_to_public",
    "AppMigrationRun.name",
    "AppPublishSummary.changes",
    "AppRole.description",
    "AppStageError.details", // binding names and pointers from the archive
    "AppTrace.spans.app_name",
    "AppTrace.spans.attributes",
    "AppTrace.spans.name",
    "AuditEntry.data", // old and new names, labels, reasons
    "AuditEntry.on_behalf_of_display_name",
    "AuditEntry.user_agent",         // sent by the client
    "BatchItemResult.error.message", // can quote a name
    "Change.on_behalf_of_display_name",
    "ClassSuggestion.reason", // `suggestColumnClasses` (review-K-1 N-6)
    "ColumnRef.column",       // identifiers made by migrations
    "ColumnRef.schema",
    "ColumnRef.table",
    "DatabaseAccessGrant.agent_display_name",
    "DatabaseAccessGrant.granted_by_display_name",
    "DatabaseAccessGrant.reason", // the agent's reason of an approved request
    "DatabaseApproval.comment",   // people write it; marked too (backlog 2026-11-09 S-15)
    "DatabaseApproval.decided_by_display_name",
    "DatabaseApproval.migration_name",
    "DatabaseApproval.statement",
    "DatabaseApproval.tables", // names that the agent's statement gives
    "DatabaseColumn.confirmed_by_display_name",
    "DatabaseColumn.type", // can be a tenant-defined type name
    "DatabaseManifest.data_classes.propertyNames", // column names (backlog 2026-11-09 S-15)
    "DatabaseManifest.migrations",
    "DatabaseMigration.closed_to_public", // names of tables and routines
    "DatabaseMigration.error",            // quotes identifiers
    "DatabaseMigration.name",
    "DatabaseQueryLogEntry.statement",
    "DatabaseTable.columns.name",
    "DatabaseTable.columns.type",
    "DatabaseTable.foreign_keys.columns",
    "DatabaseTable.foreign_keys.references_columns",
    "DatabaseTable.foreign_keys.references_schema",
    "DatabaseTable.foreign_keys.references_table",
    "DatabaseTable.name",
    "DatabaseTable.primary_key",
    "DatabaseTable.schema",
    "DiffChange.label", // the diff comes from file content
    "DiffChange.new",
    "DiffChange.old",
    "DiffChange.path",
    "Error.error.details", // binding names and pointers from an archive (step 3)
    "Error.error.message", // can quote a name or an identifier
    "GET /v1/nodes/{node_id}/content 200", // file content
    "GET /v1/nodes/{node_id}/content 206",
    "GrantRequestDetails.reason", // `requestDatabaseAccessGrant`
    "GranteeUser.display_name",
    "IssueContent.body",
    "IssueContent.fields",
    "IssueContent.title",
    "IssueEvent.browser",
    "IssueEvent.error",
    "IssueEvent.route",
    "IssueReceipt.issue_title",
    "IssueReport.browser",
    "IssueReport.choices.field",
    "IssueReport.revealed",
    "IssueReport.route",
    "JournalEntry.data", // names, labels
    "JournalEntry.on_behalf_of_display_name",
    "Me.on_behalf_of_display_name",
    "Member.display_name",
    "Node.name",
    "Node.type",               // MIME type or folder type, set by the writer
    "OAuthClient.client_name", // dynamic client registration
    "PlannedColumn.type",
    "PrincipalRef.display_name", // an agent's name
    "ProjectPublicationItem.public_schema",
    "QueryResult.rows", // also `content_trust: untrusted` on the wire
    "RestorePoint.label",
    "ResultColumn.name",
    "ResultColumn.source.column",
    "ResultColumn.source.schema",
    "ResultColumn.source.table",
    "ResultColumn.type",
    "RetiredAppAddress.used_by_name", // the name of a deleted app (card ADDR-1)
    "SearchHit.path",
    "SharedItem.tenant_name",
    "Tag.name",
    "TelemetryField.field",
    "TelemetryField.suggestion_reason",
    "Template.description",
    "Template.name",
    "TemplateSetup.open_placeholders",
    "TemplateSetup.steps.message",
    "TemplateSetup.steps.name",
    "Tenant.name",
    "Upload.content_type",
    "User.display_name",
    "Version.content_type",
    "Version.label", // `setVersionLabel`, `updateDatabaseManifest`
    "Version.on_behalf_of_display_name",
];

/// Keys that only structure a schema; they are left out of a field's name.
const STRUCTURE: &[&str] = &["properties", "items", "allOf", "oneOf", "anyOf", "-"];

/// The YAML key of a line, without quotes, or `None` for a line that is not `key:`.
fn key_of(rest: &str) -> Option<String> {
    let rest = rest.trim_end();
    if rest.starts_with('#') || rest.is_empty() {
        return None;
    }
    let (raw, after) = if let Some(q) = rest.strip_prefix('\'') {
        let end = q.find('\'')?;
        (&q[..end], &q[end + 1..])
    } else {
        let end = rest
            .find(": ")
            .or_else(|| rest.strip_suffix(':').map(|r| r.len()))?;
        (&rest[..end], &rest[end..])
    };
    after.starts_with(':').then(|| raw.to_string())
}

/// Every marked field of the contract, by the name described at [`UNTRUSTED_FIELDS`].
fn marked_fields() -> BTreeSet<String> {
    // (indent, key) of the open mappings.
    let mut stack: Vec<(usize, String)> = Vec::new();
    // While inside a block scalar: the indent of its key.
    let mut block: Option<usize> = None;
    let mut found = BTreeSet::new();
    for line in OPENAPI.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut indent = line.len() - line.trim_start().len();
        if let Some(b) = block {
            if indent > b {
                continue;
            }
            block = None;
        }
        let mut rest = &line[indent..];
        if let Some(item) = rest.strip_prefix("- ") {
            stack.retain(|(i, _)| *i < indent);
            stack.push((indent, "-".to_string()));
            indent += 2;
            rest = item;
        }
        let Some(key) = key_of(rest) else { continue };
        stack.retain(|(i, _)| *i < indent);
        let value = rest[rest.find(':').map_or(0, |p| p + 1)..].trim();
        if key == MARK_KEY {
            assert_eq!(value, "untrusted", "{MARK_KEY} has one value: untrusted");
            found.insert(field_name(&stack));
            continue;
        }
        if value.starts_with('|') || value.starts_with('>') {
            block = Some(indent);
        }
        stack.push((indent, key));
    }
    // Every line that is the mark key (prose that names the mark is not a key line).
    let count = OPENAPI
        .lines()
        .filter(|l| l.trim_start().starts_with(&format!("{MARK_KEY}:")))
        .count();
    assert_eq!(
        found.len(),
        count,
        "the scanner missed marks, or a field is marked twice"
    );
    found
}

/// The name of the field whose mapping is `stack`.
fn field_name(stack: &[(usize, String)]) -> String {
    let keys: Vec<&str> = stack.iter().map(|(_, k)| k.as_str()).collect();
    match keys.as_slice() {
        ["components", "schemas", rest @ ..] => rest
            .iter()
            .filter(|k| !STRUCTURE.contains(k))
            .copied()
            .collect::<Vec<_>>()
            .join("."),
        ["paths", path, method, "responses", status, ..] => {
            format!("{} {path} {status}", method.to_uppercase())
        }
        other => panic!("{MARK_KEY} in an unexpected place: {}", other.join("/")),
    }
}

#[test]
fn the_list_is_sorted_and_unique() {
    let mut sorted = UNTRUSTED_FIELDS.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted, UNTRUSTED_FIELDS,
        "keep UNTRUSTED_FIELDS sorted and unique"
    );
}

/// Every field that an agent writes and others read carries the mark, and only those.
#[test]
fn every_agent_written_field_is_marked_untrusted() {
    let marked = marked_fields();
    let listed: BTreeSet<String> = UNTRUSTED_FIELDS.iter().map(|s| s.to_string()).collect();
    let not_marked: Vec<_> = listed.difference(&marked).collect();
    let not_listed: Vec<_> = marked.difference(&listed).collect();
    assert!(
        not_marked.is_empty(),
        "these fields hold text that an agent wrote but carry no `{MARK_KEY}: untrusted` in \
         contracts/openapi.yaml (decision 0005 B-3): {not_marked:?}"
    );
    assert!(
        not_listed.is_empty(),
        "these fields are marked untrusted in contracts/openapi.yaml but are not in \
         UNTRUSTED_FIELDS; add them (a mark is removed only by a decision): {not_listed:?}"
    );
}

/// `QueryResult` keeps the wire-level mark that the field marks follow.
#[test]
fn query_results_say_untrusted_on_the_wire() {
    let start = OPENAPI
        .find("\n    QueryResult:\n")
        .expect("QueryResult schema")
        + 1;
    // The schema ends at the next key of the same level.
    let body: String = OPENAPI[start..]
        .lines()
        .enumerate()
        .take_while(|(i, l)| *i == 0 || l.is_empty() || l.starts_with("     "))
        .map(|(_, l)| format!("{l}\n"))
        .collect();
    let required = body
        .lines()
        .find(|l| l.starts_with("      required: "))
        .expect("required line of QueryResult");
    assert!(
        required.contains("content_trust"),
        "QueryResult requires content_trust"
    );
    assert!(
        body.contains(
            "        content_trust:\n          type: string\n          const: untrusted\n"
        ),
        "QueryResult.content_trust is the const `untrusted`"
    );
}

/// Every tool whose answer can carry untrusted text tells the agent to treat it as data.
#[test]
fn tools_with_untrusted_answers_say_so() {
    let doc: serde_json::Value = serde_json::from_str(TOOLS_JSON).expect("tools.json");
    let tools = doc["tools"].as_array().expect("tools");
    let mut flagged = 0;
    for t in tools {
        let name = t["name"].as_str().expect("name");
        let untrusted = t["untrusted_output"]
            .as_bool()
            .unwrap_or_else(|| panic!("tool {name}: no untrusted_output; run gen-tools.mjs"));
        if !untrusted {
            continue;
        }
        flagged += 1;
        let text = format!(
            "{} {}",
            t["description"].as_str().unwrap_or_default(),
            t["notes"].as_str().unwrap_or_default()
        );
        assert!(
            text.contains(PHRASE),
            "tool {name}: its answer can carry text that an agent wrote (fields marked \
             {MARK_KEY}: untrusted); its description in contracts/mcp/tools.yaml must say to \
             treat it as \"{PHRASE}\" (decision 0005 B-3)"
        );
    }
    // The node, change and database tools all name actors and nodes.
    assert!(
        flagged > 40,
        "only {flagged} tools flagged: the generator lost the marks"
    );
}
