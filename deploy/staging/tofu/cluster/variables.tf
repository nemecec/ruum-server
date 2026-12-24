variable "state_passphrase" {
  description = "Passphrase of the state encryption (TOFU_STATE_PASSPHRASE)."
  type        = string
  sensitive   = true
  validation {
    condition     = length(var.state_passphrase) >= 32
    error_message = "TOFU_STATE_PASSPHRASE must be at least 32 characters."
  }
}

variable "registry_pull_password" {
  description = "Password of the cluster registry's read-only user ruum-pull, for the containerd mirror of every node (STG_REGISTRY_PULL_PASSWORD, card I6-13)."
  type        = string
  sensitive   = true
  validation {
    condition     = can(regex("^[A-Za-z0-9]{32,}$", var.registry_pull_password))
    error_message = "STG_REGISTRY_PULL_PASSWORD must be 32 or more letters and digits (secrets-init.sh)."
  }
}

variable "location" {
  description = "Hetzner location. Ruum starts in Helsinki (DESIGN 13)."
  type        = string
  default     = "fsn1"
}

variable "server_type" {
  description = "Server type of the nodes (versions.env HCLOUD_SERVER_TYPE)."
  type        = string
  default     = "cx23"
}

variable "node_count" {
  description = "Number of Talos nodes, all control plane and worker. 3, or 4 as the last step within the budget."
  type        = number
  default     = 3
  validation {
    condition     = var.node_count == 3 || var.node_count == 4
    error_message = "node_count is 3 (etcd quorum) or 4 (the last step within EUR 50, review 2 C-1)."
  }
}

variable "data_volume_gb" {
  description = "Size of the volume of the data cluster in GB (DATA_VOLUME_GB of versions.env), 0 without one (DATA_CLUSTER off)."
  type        = number
  default     = 0
  validation {
    condition     = var.data_volume_gb == 0 || (var.data_volume_gb >= 10 && var.data_volume_gb <= 50)
    error_message = "data_volume_gb is 0, or 10 (Hetzner's smallest volume) to 50 (the budget)."
  }
}

variable "data_node" {
  description = "The node that has the volume of the data cluster (DATA_NODE of versions.env)."
  type        = string
  default     = "stg-3"
  validation {
    condition     = can(regex("^stg-[1-4]$", var.data_node))
    error_message = "data_node is one of the nodes stg-1 to stg-4."
  }
}

variable "lb_type" {
  description = "Load balancer type."
  type        = string
  default     = "lb11"
}

variable "talos_image" {
  description = "ID of the Talos snapshot (label os=talos). up.sh finds it or uploads it first."
  type        = string
}

variable "talos_version" {
  description = "Talos version (versions.env TALOS_VERSION)."
  type        = string
}

variable "kubernetes_version" {
  description = "Kubernetes version (versions.env KUBERNETES_VERSION, without the v)."
  type        = string
}

variable "talos_installer_image" {
  description = "Installer image for upgrades (versions.env TALOS_INSTALLER_IMAGE)."
  type        = string
}

variable "admin_cidrs" {
  description = "The one source allowed to reach the Talos API (50000) and the Kubernetes API (6443): the build server's fixed public IPv4 address as a /32 (the Mac reaches the APIs through an SSH tunnel over it). up.sh reads it from the Hetzner API at plan time (steps.sh admin_cidrs)."
  type        = list(string)
  validation {
    condition     = length(var.admin_cidrs) == 1 && alltrue([for c in var.admin_cidrs : can(regex("^([0-9]{1,3}\\.){3}[0-9]{1,3}/32$", c))])
    error_message = "admin_cidrs must be exactly one IPv4 address as a /32 (the build server), never a wider range."
  }
}

variable "talos_endpoints" {
  description = "The Talos API endpoint to keep per Talos resource (keys stg-N and bootstrap): the endpoint of the state for a resource that the plan does not create or change (steps.sh plan_cluster). Every other resource dials its node through the admin tunnel, 127.0.0.1:1500N (backlog O-21)."
  type        = map(string)
  default     = {}
  validation {
    condition     = alltrue([for k, v in var.talos_endpoints : can(regex("^(stg-[1-4]|bootstrap)$", k)) && can(regex("^(127\\.0\\.0\\.1:1500[1-4]|([0-9]{1,3}\\.){3}[0-9]{1,3})$", v))])
    error_message = "talos_endpoints: keys stg-1 to stg-4 or bootstrap; values 127.0.0.1:1500N (the admin tunnel) or an IPv4 address (a node's own public address, kept from the state)."
  }
}

variable "bucket_blobs" {
  description = "Hetzner bucket of the Ruum chunks (destroyed with staging)."
  type        = string
  default     = "ruum-staging-blobs-768usm"
}

variable "bucket_static" {
  description = "Hetzner bucket of the static app files, written only by ruum-server (decision 0008-4; destroyed with staging)."
  type        = string
  default     = "ruum-staging-static-768usm"
}
