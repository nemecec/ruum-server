-- What must hold on the data cluster after its set-up (card DATA-STG). k8s/apply-data.sh runs it as the
-- superuser at every platform step, before ruum-server gets the address of the cluster.
\set ON_ERROR_STOP on
SET search_path = pg_catalog, pg_temp;
-- The database that CloudNativePG makes: nobody but its owner opens it.
REVOKE CONNECT, TEMPORARY ON DATABASE ruum_home FROM PUBLIC;
DO $$
DECLARE found text;
BEGIN
  SELECT string_agg(rolname, ', ') INTO found FROM pg_roles
   WHERE (rolsuper OR rolreplication OR rolbypassrls) AND rolname NOT IN ('postgres', 'streaming_replica') AND rolname !~ '^pg_';
  IF found IS NOT NULL THEN RAISE EXCEPTION 'roles with more rights than they may have: %', found; END IF;
  IF NOT has_parameter_privilege('ruum_dbhost', 'temp_file_limit', 'SET') THEN
    RAISE EXCEPTION 'ruum_dbhost may not SET temp_file_limit (backlog D5-3): one app could fill the disk';
  END IF;
  -- A database that PUBLIC may open is open to the app roles of every tenant.
  SELECT string_agg(datname, ', ') INTO found FROM pg_database d
   WHERE datname <> 'template0' AND EXISTS (SELECT 1 FROM aclexplode(coalesce(d.datacl, acldefault('d', d.datdba))) a
                                             WHERE a.grantee = 0 AND a.privilege_type IN ('CONNECT', 'TEMPORARY'));
  IF found IS NOT NULL THEN RAISE EXCEPTION 'databases that everybody may open: %', found; END IF;
  SELECT string_agg(name || '=' || setting, ', ') INTO found FROM pg_settings
   WHERE (name = 'ssl' AND setting <> 'on') OR (name = 'password_encryption' AND setting <> 'scram-sha-256')
      OR (name = 'max_prepared_transactions' AND setting <> '0') OR (name = 'max_worker_processes' AND setting <> '0') OR (name = 'log_min_error_statement' AND setting <> 'panic')
      OR (name = 'log_min_messages' AND setting <> 'log') OR (name = 'jit' AND setting <> 'off');
  IF found IS NOT NULL THEN RAISE EXCEPTION 'settings that must be others: %', found; END IF;
  -- The memory limit of each process (T-401), as this session has it.
  IF pg_read_file('/proc/self/limits') !~ 'Max data size +[0-9]+ +[0-9]+ ' THEN
    RAISE EXCEPTION 'a Postgres process has no memory limit: not the image of deploy/images/ruum-postgres-data.Dockerfile';
  END IF;
  -- pg_hba.conf: TLS only, and the last word is no.
  SELECT string_agg(line_number::text, ', ') INTO found FROM pg_hba_file_rules
   WHERE error IS NOT NULL OR (type IN ('host', 'hostnossl') AND auth_method <> 'reject'
     AND line_number < (SELECT min(line_number) FROM pg_hba_file_rules WHERE auth_method = 'reject' AND address = 'all'));
  IF found IS NOT NULL THEN RAISE EXCEPTION 'pg_hba.conf lines that let a client in without TLS: %', found; END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_hba_file_rules WHERE auth_method = 'reject' AND address = 'all') THEN
    RAISE EXCEPTION 'pg_hba.conf does not refuse everything else';
  END IF;
END $$;
