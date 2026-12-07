# Erase one visitor's raw telemetry

A manager requests this amber action for one app. The command deletes the visitor's keys, including keys under a report hold. Key deletion is irreversible. Pseudonyms remain readable until the app's telemetry retention ends.

1. Verify the requesting manager's identity through the operations request.
2. Check the tenant, app, requesting manager and app-specific pairwise subject against that request. The approval covers all five parameters (`request`, `tenant`, `app`, `manager`, `subject`); take the command arguments only from the approved request, never retype them.
3. Follow the amber procedure for `telemetry.delete_end_user`.
4. Run the command in the server environment for that tenant.

   ```sh
   ruum-server telemetry-shred "$tenant_id" "$app_id" "$manager_id" "$pairwise_subject"
   ```

5. Record the exit status and key count in the request.

The command checks the manager's current permission on the app. It also marks the subject as erased in that app, so later visits of the same subject keep no raw copy. A successful retry can report zero keys. The audit entry names the app and the requesting manager.
