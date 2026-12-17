-- The sweep of app images (card REG-CAP; backlog T-287 and I613-4).
--
-- Expand only (design 12.7, decision 42): two new nullable columns. The previous release does not
-- read or write them, and its inserts leave them null.
--
-- `image_unkept_at`: when a sweep first saw that no rule keeps this deployment's image (its
-- preview ended, and no sandbox of it runs). The sweep deletes the image only a grace time
-- after it (Kimi review of REG-CAP, findings 1 and 2: a publish or a sandbox wake that read the
-- deployment just before it ended still has its image while it finishes). A sweep that finds
-- the deployment kept again (a sandbox of it runs) clears it.
--
-- `image_swept_at`: when the platform's sweep deleted the image of this deployment from the
-- cluster registry, or found it gone. A deployment whose image is no longer needed (a failed,
-- expired, superseded or rolled back preview) gets it once; later sweeps skip the row, so they do
-- not ask the registry again for every ended deployment. A live deployment of the release history
-- never gets it while its app exists (its image stays for a rollback).

alter table app_deployments add column image_swept_at timestamptz;
alter table app_deployments add column image_unkept_at timestamptz;
