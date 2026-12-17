-- The sweep of app images (card REG-CAP; backlog T-287 and I613-4).
--
-- Expand only (design 12.7, decision 42): one new nullable column. The previous release does not
-- read or write it, and its inserts leave it null.
--
-- `image_swept_at`: when the platform's sweep deleted the image of this deployment from the
-- cluster registry, or found it gone. A deployment whose image is no longer needed (a failed,
-- expired, superseded or rolled back preview) gets it once; later sweeps skip the row, so they do
-- not ask the registry again for every ended deployment. A live deployment of the release history
-- never gets it while its app exists (its image stays for a rollback).

alter table app_deployments add column image_swept_at timestamptz;
