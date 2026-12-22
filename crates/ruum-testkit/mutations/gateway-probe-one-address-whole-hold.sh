# The app gateway probes one address for at most a second, then asks the core again whose it is
# (card SBX-2, finding S-6). Security rule: when the sandbox ended, its address may be another
# tenant's, whose listener would count as the app's.
DESCRIPTION="the gateway probes one address for its whole hold"
FILE="crates/ruum-gateway/src/sandbox.rs"
PERL='s/self\.config\.hold\.min\(PROBE_ONE_ADDRESS\)/self.config.hold/'
TESTS="-p ruum-gateway --lib an_address_is_not_probed_for_long_without_asking_whose_it_is"
PLACEHOLDER=0
