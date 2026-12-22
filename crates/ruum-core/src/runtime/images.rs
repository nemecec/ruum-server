//! The app images in the cluster registry as the platform's sweep sees them (card REG-CAP,
//! backlog T-287 and I613-4): a module border ([`ImageRegistry`]) with an in-memory
//! implementation ([`super::MemoryRegistry`]) and a real one over the OCI distribution API
//! (`ruum_runtime::images::RegistryImages`), and one conformance suite ([`run_images`]) for
//! both.
//!
//! The registry has one repository per tenant and app, `ruum/<tenant>/<app>`
//! ([`ImageRepo::name`]). A builder pushes each image once, with the ID of its deployment as
//! the tag ([`image_tag`]): only tagged manifests can be listed through the distribution API, so
//! the tag is what lets the sweep find an image whose deployment never recorded it (a preview
//! that ended while it built, a server that stopped between the push and the record). The tag
//! is never moved: the push credential may create, not update. Only after its image was deleted
//! can a tag come again with another digest (a rebuilt release, card APP-HEAL). The runtime still runs every
//! image by its digest only.
//!
//! The reader of this border holds a delete right of its own (on `ruum/**` only, never on the
//! base images, and no right to push). [`ImageRegistry::delete`] deletes a manifest by its
//! digest, which removes its tags too. The registry's garbage collection then frees the blobs
//! that no manifest names, and removes a repository with none left.

use super::{OciDigest, RuntimeError};
use crate::ids::{NodeId, TenantId};
use async_trait::async_trait;
use std::collections::HashSet;
use uuid::Uuid;

/// The prefix of every app repository.
pub const REPOSITORY_PREFIX: &str = "ruum/";

/// The tag of the image a deployment's build pushes: the deployment ID (hyphenated, lowercase;
/// a valid OCI tag).
pub fn image_tag(deployment: Uuid) -> String {
    deployment.hyphenated().to_string()
}

/// The repository of one app: `ruum/<tenant>/<app>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ImageRepo {
    pub tenant: TenantId,
    pub app: NodeId,
}

impl ImageRepo {
    /// The repository name (the same as the builders' `ruum_runtime::repository`).
    pub fn name(&self) -> String {
        format!("{REPOSITORY_PREFIX}{}/{}", self.tenant.0, self.app.0)
    }

    /// The repository of a name, when it is exactly `ruum/<uuid>/<uuid>` with both UUIDs in
    /// their canonical form (lowercase, hyphenated). Any other name (a base image, a name with
    /// more parts, an upper-case UUID) is `None`: the sweep never touches it.
    pub fn parse(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(REPOSITORY_PREFIX)?;
        let (tenant, app) = rest.split_once('/')?;
        let canonical = |s: &str| -> Option<Uuid> {
            let u = Uuid::parse_str(s).ok()?;
            (u.hyphenated().to_string() == s).then_some(u)
        };
        Some(Self {
            tenant: TenantId(canonical(tenant)?),
            app: NodeId(canonical(app)?),
        })
    }
}

/// One blob that a manifest names (its config or a layer).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageBlob {
    pub digest: OciDigest,
    pub size: u64,
}

/// One image manifest in a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredImage {
    /// The digest of the manifest.
    pub digest: OciDigest,
    /// The tag it was listed by (the deployment of its build), if any.
    pub tag: Option<String>,
    /// The size of the manifest itself.
    pub manifest_size: u64,
    /// The blobs it names.
    pub blobs: Vec<ImageBlob>,
}

impl StoredImage {
    /// The deployment of its build: the tag, when it is a canonical UUID.
    pub fn deployment(&self) -> Option<Uuid> {
        let tag = self.tag.as_deref()?;
        let u = Uuid::parse_str(tag).ok()?;
        (u.hyphenated().to_string() == tag).then_some(u)
    }
}

/// The bytes of the images of one repository: every blob once (a repository stores a blob
/// once, also when many of its manifests name it), and every manifest once.
pub fn repo_bytes<'a>(images: impl IntoIterator<Item = &'a StoredImage>) -> u64 {
    let mut blobs: HashSet<&OciDigest> = HashSet::new();
    let mut manifests: HashSet<&OciDigest> = HashSet::new();
    let mut total = 0u64;
    for image in images {
        if manifests.insert(&image.digest) {
            total = total.saturating_add(image.manifest_size);
        }
        for b in &image.blobs {
            if blobs.insert(&b.digest) {
                total = total.saturating_add(b.size);
            }
        }
    }
    total
}

/// The app images of the cluster registry (see the module docs).
#[async_trait]
pub trait ImageRegistry: Send + Sync {
    /// A short name for reports (`memory`, `registry`).
    fn name(&self) -> &str;

    /// Every app repository in the registry, of every tenant (the platform's sweep; each
    /// tenant's part is then handled on its own). Names that are not app repositories are left
    /// out.
    async fn repositories(&self) -> Result<Vec<ImageRepo>, RuntimeError>;

    /// The tagged images of one repository (an empty list for a repository that does not
    /// exist).
    async fn tagged(&self, repo: ImageRepo) -> Result<Vec<StoredImage>, RuntimeError>;

    /// The image that the build of `deployment` tagged ([`image_tag`]), as the registry holds it
    /// now: never from a cache, since a rebuilt release has another digest under its tag than
    /// the image that was lost (card APP-HEAL). `None` when there is no such tag. This default
    /// suits an implementation whose [`ImageRegistry::tagged`] keeps no cache.
    async fn tagged_by(
        &self,
        repo: ImageRepo,
        deployment: Uuid,
    ) -> Result<Option<StoredImage>, RuntimeError> {
        Ok(self
            .tagged(repo)
            .await?
            .into_iter()
            .find(|i| i.deployment() == Some(deployment)))
    }

    /// One image of the repository by its digest (tagged or not); `None` when it is not there.
    async fn image(
        &self,
        repo: ImageRepo,
        digest: &OciDigest,
    ) -> Result<Option<StoredImage>, RuntimeError>;

    /// Whether the registry holds the manifest `digest` in the repository now: always asks the
    /// registry, never a cache (the last check before a release commits, Kimi re-check 3 of
    /// REG-CAP: another server may have deleted the image since this one read it).
    async fn contains(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError>;

    /// Deletes the manifest `digest` of the repository, and so its tags. False when it was not
    /// there. Only this repository changes, also when another one holds the same digest.
    async fn delete(&self, repo: ImageRepo, digest: &OciDigest) -> Result<bool, RuntimeError>;
}

/// What the conformance suite needs besides the registry: a way to push an image as a build of
/// `deployment` would (its tag is [`image_tag`]), with a payload that makes its digest unique.
#[async_trait]
pub trait ImagesFixture: Send + Sync {
    fn registry(&self) -> &dyn ImageRegistry;
    async fn push(&self, repo: ImageRepo, deployment: Uuid, payload: &[u8]) -> OciDigest;
}

/// The conformance suite of [`ImageRegistry`]: every implementation passes it.
pub async fn run_images(f: &dyn ImagesFixture) {
    let r = f.registry();
    let t1 = TenantId(Uuid::now_v7());
    let t2 = TenantId(Uuid::now_v7());
    let a = ImageRepo {
        tenant: t1,
        app: NodeId(Uuid::now_v7()),
    };
    let b = ImageRepo {
        tenant: t1,
        app: NodeId(Uuid::now_v7()),
    };
    let other = ImageRepo {
        tenant: t2,
        app: a.app,
    };
    let (d1, d2, d3, d4) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    let i1 = f.push(a, d1, b"image one").await;
    let i2 = f.push(a, d2, b"image two").await;
    let i3 = f.push(b, d3, b"image three").await;
    let i4 = f.push(other, d4, b"image one").await;

    // Every app repository is listed, with its tenant and app.
    let repos: HashSet<ImageRepo> = r.repositories().await.unwrap().into_iter().collect();
    for repo in [a, b, other] {
        assert!(repos.contains(&repo), "{} is listed", repo.name());
    }

    // The tagged images of one repository, by their deployments, with their sizes.
    let mut listed = r.tagged(a).await.unwrap();
    listed.sort_by_key(|i| i.deployment());
    let mut want = vec![(d1, i1.clone()), (d2, i2.clone())];
    want.sort();
    assert_eq!(
        listed
            .iter()
            .map(|i| (i.deployment().unwrap(), i.digest.clone()))
            .collect::<Vec<_>>(),
        want
    );
    for i in &listed {
        assert!(repo_bytes([i]) > 0, "an image has bytes");
    }
    assert!(
        r.tagged(ImageRepo {
            tenant: t2,
            app: NodeId(Uuid::now_v7()),
        })
        .await
        .unwrap()
        .is_empty(),
        "a repository that does not exist has no images"
    );

    // By the deployment of its build: only its own tag, in its own repository.
    let got = r.tagged_by(a, d1).await.unwrap().expect("image one");
    assert_eq!((got.deployment(), got.digest), (Some(d1), i1.clone()));
    assert!(r.tagged_by(a, d3).await.unwrap().is_none());
    assert!(r.tagged_by(other, d1).await.unwrap().is_none());

    // By digest: only in its own repository.
    let got = r.image(a, &i1).await.unwrap().expect("image one");
    assert_eq!(got.digest, i1);
    assert!(r.image(b, &i1).await.unwrap().is_none());
    assert!(r.contains(a, &i1).await.unwrap());
    assert!(!r.contains(b, &i1).await.unwrap());

    // A delete removes the manifest and its tag, in this repository only.
    assert!(r.delete(a, &i1).await.unwrap());
    assert!(
        !r.delete(a, &i1).await.unwrap(),
        "a second delete finds nothing"
    );
    assert!(r.image(a, &i1).await.unwrap().is_none());
    assert!(!r.contains(a, &i1).await.unwrap());
    assert!(r.tagged_by(a, d1).await.unwrap().is_none());
    let left: Vec<OciDigest> = r
        .tagged(a)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.digest)
        .collect();
    assert_eq!(left, vec![i2.clone()]);
    assert!(
        r.image(other, &i4).await.unwrap().is_some(),
        "the same content of another tenant stays"
    );
    assert!(r.image(b, &i3).await.unwrap().is_some());
    assert!(
        !r.delete(b, &i2).await.unwrap(),
        "a digest of another repository"
    );
    assert!(r.image(a, &i2).await.unwrap().is_some());

    // A repository that does not exist holds no image: a recorded digest of it is not there,
    // and its delete finds nothing (zot answers 400 NAME_UNKNOWN; card SWEEP-FIX: that failed
    // every sweep on staging).
    let none = ImageRepo {
        tenant: t1,
        app: NodeId(Uuid::now_v7()),
    };
    assert!(r.image(none, &i1).await.unwrap().is_none());
    assert!(!r.contains(none, &i1).await.unwrap());
    assert!(
        !r.delete(none, &i1).await.unwrap(),
        "a delete in a repository that does not exist"
    );
    assert!(r.image(a, &i2).await.unwrap().is_some());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{Environment, MemoryRegistry, WorkloadIdentity};
    use std::sync::Arc;

    struct Memory(Arc<MemoryRegistry>);

    #[async_trait]
    impl ImagesFixture for Memory {
        fn registry(&self) -> &dyn ImageRegistry {
            &*self.0
        }

        async fn push(&self, repo: ImageRepo, deployment: Uuid, payload: &[u8]) -> OciDigest {
            let digest = OciDigest::of(payload);
            let identity = WorkloadIdentity {
                tenant: repo.tenant,
                app: repo.app,
                deployment,
                environment: Environment::Preview,
            };
            self.0.push_sized(&identity, &digest, payload.len() as u64);
            digest
        }
    }

    #[tokio::test]
    async fn the_memory_registry_passes_the_images_suite() {
        run_images(&Memory(MemoryRegistry::new())).await;
    }

    #[test]
    fn only_canonical_app_repositories_parse() {
        let t = Uuid::now_v7();
        let a = Uuid::now_v7();
        let ok = format!("ruum/{t}/{a}");
        assert_eq!(
            ImageRepo::parse(&ok).map(|r| r.name()),
            Some(ok.clone()),
            "round trip"
        );
        for bad in [
            "ruum-base/node22".to_owned(),
            format!("ruum/{t}"),
            format!("ruum/{t}/{a}/x"),
            format!("ruum/{}/{a}", t.to_string().to_uppercase()),
            format!("ruum/{}/{a}", t.simple()),
            format!("other/{t}/{a}"),
            format!("ruum//{a}"),
        ] {
            assert_eq!(ImageRepo::parse(&bad), None, "{bad}");
        }
    }

    #[test]
    fn a_repository_counts_each_blob_once() {
        let blob = |s: &[u8], size| ImageBlob {
            digest: OciDigest::of(s),
            size,
        };
        let base = blob(b"base", 1000);
        let one = StoredImage {
            digest: OciDigest::of(b"m1"),
            tag: None,
            manifest_size: 10,
            blobs: vec![base.clone(), blob(b"l1", 100)],
        };
        let two = StoredImage {
            digest: OciDigest::of(b"m2"),
            tag: None,
            manifest_size: 20,
            blobs: vec![base, blob(b"l2", 200)],
        };
        assert_eq!(repo_bytes([&one]), 1110);
        assert_eq!(repo_bytes([&one, &two]), 1000 + 100 + 200 + 10 + 20);
        assert_eq!(repo_bytes([&one, &one]), 1110, "a manifest counts once");
    }

    #[test]
    fn the_deployment_is_a_canonical_tag() {
        let d = Uuid::now_v7();
        let mut i = StoredImage {
            digest: OciDigest::of(b"m"),
            tag: Some(image_tag(d)),
            manifest_size: 1,
            blobs: Vec::new(),
        };
        assert_eq!(i.deployment(), Some(d));
        i.tag = Some(d.simple().to_string());
        assert_eq!(i.deployment(), None);
        i.tag = Some("latest".into());
        assert_eq!(i.deployment(), None);
    }
}
