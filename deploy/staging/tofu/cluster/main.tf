locals {
  # Every resource that can carry labels carries these (check-plan.sh refuses any that does not).
  labels = {
    env          = "staging"
    "managed-by" = "tofu"
    project      = "ruum"
  }
  node_labels = merge(local.labels, { role = "node" })

  network_cidr = "10.20.0.0/16"
  subnet_cidr  = "10.20.1.0/24"
  lb_ip        = "10.20.1.5"
  nodes = {
    for i in range(1, var.node_count + 1) : "stg-${i}" => {
      index      = i
      private_ip = cidrhost(local.subnet_cidr, 10 + i)
    }
  }
}

# --- DNS zones: data sources only (review 1 B-9). Never an hcloud_zone resource. ---
data "hcloud_zone" "ruum_space" {
  name = "ruum.space"
}

data "hcloud_zone" "ruumapps_net" {
  name = "ruumapps.net"
}

# An existing project key (read only, never changed), only so Hetzner sends no root password
# mail. Talos ignores it.
data "hcloud_ssh_key" "buildbox" {
  name = "ruum-buildbox"
}

# --- Network ---
resource "hcloud_network" "staging" {
  name     = "ruum-staging"
  ip_range = local.network_cidr
  labels   = local.labels
}

resource "hcloud_network_subnet" "nodes" {
  network_id   = hcloud_network.staging.id
  type         = "cloud"
  network_zone = "eu-central"
  ip_range     = local.subnet_cidr
}

# --- Firewall: attached at server create (review 1 B-2), IPv4 and IPv6. ---
# Hetzner firewalls do not filter the private network: the load balancer and node-to-node
# traffic (etcd, kubelet, Flannel) pass over it. Nothing else is open on the public addresses.
resource "hcloud_firewall" "nodes" {
  name   = "ruum-staging-nodes"
  labels = local.labels

  rule {
    description = "Talos API from the build server (admin SSH tunnel)"
    direction   = "in"
    protocol    = "tcp"
    port        = "50000"
    source_ips  = var.admin_cidrs
  }

  rule {
    description = "Kubernetes API from the build server (admin SSH tunnel)"
    direction   = "in"
    protocol    = "tcp"
    port        = "6443"
    source_ips  = var.admin_cidrs
  }

  rule {
    description = "ICMP from the build server (review stgsec S-13)"
    direction   = "in"
    protocol    = "icmp"
    source_ips  = var.admin_cidrs
  }
}

resource "hcloud_placement_group" "nodes" {
  name   = "ruum-staging-nodes"
  type   = "spread"
  labels = local.labels
}

# --- Public addresses: explicit, labelled, so a sweep by label finds them (review 2 D-2). ---
resource "hcloud_primary_ip" "v4" {
  for_each    = local.nodes
  name        = "${each.key}-v4"
  type        = "ipv4"
  location    = var.location
  auto_delete = false
  labels      = local.node_labels
}

# No per-node IPv6 address: the account's primary IP limit (decided 2026-11-11). Public traffic
# reaches the cluster through the load balancer, which keeps its own IPv4 and IPv6.

# --- Servers: Talos snapshot, no user_data (review 1 B-1), firewall from the first boot. ---
# The node boots into Talos maintenance mode. talos_machine_configuration_apply below sends the
# machine config over the firewalled Talos API (open only to the build server; README "Admin access").
resource "hcloud_server" "node" {
  for_each           = local.nodes
  name               = each.key
  server_type        = var.server_type
  image              = var.talos_image
  location           = var.location
  labels             = local.node_labels
  firewall_ids       = [hcloud_firewall.nodes.id]
  placement_group_id = hcloud_placement_group.nodes.id
  ssh_keys           = [data.hcloud_ssh_key.buildbox.id]
  backups            = false

  public_net {
    ipv4_enabled = true
    ipv4         = hcloud_primary_ip.v4[each.key].id
    ipv6_enabled = false
  }

  network {
    network_id = hcloud_network.staging.id
    ip         = each.value.private_ip
  }

  lifecycle {
    # A new snapshot must not replace running nodes: upgrades go through talosctl
    # (ops/upgrade-talos.sh), one node at a time.
    ignore_changes = [image, ssh_keys]
  }

  depends_on = [hcloud_network_subnet.nodes]
}

# --- The disk of the data cluster (card DATA-STG): customer data, apart from the system disk that the
# platform's Postgres is on. Made with DATA_CLUSTER=on. No plan deletes it but the destroy plan
# (check-plan.sh), so the switch off again keeps it.
resource "hcloud_volume" "data" {
  count             = var.data_volume_gb > 0 ? 1 : 0
  name              = "ruum-staging-data"
  size              = var.data_volume_gb
  server_id         = hcloud_server.node[var.data_node].id
  labels            = local.labels
  delete_protection = false
}

# --- Load balancer (made by OpenTofu, never by a cloud controller in the cluster) ---
resource "hcloud_load_balancer" "edge" {
  name               = "ruum-staging"
  load_balancer_type = var.lb_type
  location           = var.location
  labels             = local.labels
}

resource "hcloud_load_balancer_network" "edge" {
  load_balancer_id = hcloud_load_balancer.edge.id
  network_id       = hcloud_network.staging.id
  ip               = local.lb_ip
  depends_on       = [hcloud_network_subnet.nodes]
}

resource "hcloud_load_balancer_target" "nodes" {
  load_balancer_id = hcloud_load_balancer.edge.id
  type             = "label_selector"
  label_selector   = "env=staging,role=node"
  use_private_ip   = true
  depends_on       = [hcloud_load_balancer_network.edge]
}

# Health checks (backlog O-53): a TCP check kept a node in rotation whose edge listened but had
# no certificates. Port 443 now checks the ready path over HTTPS, which Caddy answers itself
# only with the public host's certificate (charts/ruum: _caddyfile.tpl, edge.yaml), so a node
# whose edge is not ready leaves the rotation. No body check: the edge of a release before
# O-53 answers the same path with the web UI (200), so a rollback of the chart keeps the nodes
# in. Port 80 goes to the Service ruum-edge-http (nodePort 30081, also edges that are not
# ready) and checks the alive path over HTTP, which needs no certificate, so a new cluster can
# answer its first ACME HTTP-01 challenges. Deploy the chart with O-53 before this change
# (README; the orchestrator steps of O-53), or the port 80 check finds nothing on 30081.
resource "hcloud_load_balancer_service" "http" {
  load_balancer_id = hcloud_load_balancer.edge.id
  protocol         = "tcp"
  listen_port      = 80
  destination_port = 30081
  proxyprotocol    = true

  health_check {
    protocol = "http"
    port     = 30081
    interval = 10
    timeout  = 5
    retries  = 3
    http {
      path         = "/_edge/alive"
      status_codes = ["200"]
    }
  }
}

resource "hcloud_load_balancer_service" "https" {
  load_balancer_id = hcloud_load_balancer.edge.id
  protocol         = "tcp"
  listen_port      = 443
  destination_port = 30443
  proxyprotocol    = true

  health_check {
    protocol = "http"
    port     = 30443
    interval = 10
    timeout  = 5
    retries  = 3
    http {
      domain       = "staging.ruum.space" # hosts.public of charts/ruum (tests/run.sh)
      path         = "/_edge/ready"
      tls          = true
      status_codes = ["200"]
    }
  }
}

# --- Hetzner Object Storage: the chunks of Ruum (destroyed with staging) ---
resource "minio_s3_bucket" "blobs" {
  bucket         = var.bucket_blobs
  acl            = "private"
  force_destroy  = true
  object_locking = false
}

# --- Hetzner Object Storage: the static app files (decision 0008-4; destroyed with staging) ---
# Only ruum-server writes; the app gateway holds no key and reads through links the server signs.
resource "minio_s3_bucket" "static" {
  bucket         = var.bucket_static
  acl            = "private"
  force_destroy  = true
  object_locking = false
}

# --- The generation of this cluster: a new CNPG backup path per create (review 2 R-2). ---
resource "terraform_data" "generation" {
  input = formatdate("YYYYMMDDhhmm", timestamp())
  lifecycle {
    ignore_changes = [input]
  }
}
