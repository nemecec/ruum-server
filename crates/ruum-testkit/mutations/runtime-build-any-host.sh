# A build is registered without the package registry's allow list (card EGRESS-1).
DESCRIPTION="a build reaches every host"
FILE="crates/ruum-runtime/src/builder/kube.rs"
PERL='s/allow: Some\(self\.cfg\.npm_hosts\.clone\(\)\)/allow: self.cfg.npm_hosts.first().cloned().filter(|h| h.is_empty()).map(|h| vec![h])/'
TESTS="-p ruum-runtime --lib a_build_starts_once_its_internet_is_open"
PLACEHOLDER=0
