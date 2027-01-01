variable "region" {
  type    = string
  default = "us-east-2"
}

variable "function_name" {
  type    = string
  default = "bedrock-api"

  validation {
    condition     = startswith(var.function_name, "bedrock-")
    error_message = "The deploy role can only manage functions named bedrock-*."
  }
}

variable "lambda_zip" {
  description = "Path to the zip produced by `cargo lambda build --release --arm64 --bin api --output-format zip`."
  type        = string
  default     = "../target/lambda/api/bootstrap.zip"
}

variable "ses_feedback_lambda_zip" {
  description = "Path to the zip produced by `cargo lambda build --release --arm64 --bin ses-feedback --output-format zip`."
  type        = string
  default     = "../target/lambda/ses-feedback/bootstrap.zip"
}

variable "lambda_boundary_name" {
  description = "Permissions boundary created by infra/bootstrap. The deploy role can only create roles that carry it."
  type        = string
  default     = "bedrock-lambda-boundary"
}

variable "database_url" {
  description = "Neon pooled connection string, exposed to the Lambda as DATABASE_URL."
  type        = string
  sensitive   = true
}

variable "api_domain" {
  description = "Custom domain for the HTTP API. Needs an ISSUED ACM certificate for this exact name in var.region; DNS lives in the h4i dns repo (dnsconfig.js)."
  type        = string
  default     = "bedrock.umdh4i.org"
}

variable "dashboard_domain" {
  description = "Domain the dashboard SPA is served from. The only origin allowed to use session-authenticated routes."
  type        = string
  default     = "dash.bedrock.umdh4i.org"
}

variable "github_org" {
  description = "GitHub organization whose members can log in to the dashboard."
  type        = string
  default     = "Hack4Impact-UMD"
}

variable "github_client_id" {
  description = "Client ID of the GitHub OAuth app used for dashboard login."
  type        = string

  validation {
    condition     = length(var.github_client_id) > 0
    error_message = "github_client_id must be set."
  }
}

variable "github_client_secret" {
  description = "Client secret of the GitHub OAuth app used for dashboard login."
  type        = string
  sensitive   = true

  validation {
    condition     = length(var.github_client_secret) > 0
    error_message = "github_client_secret must be set."
  }
}

variable "throttle_rate_limit" {
  description = "Steady-state requests per second allowed across all clients, enforced by API Gateway before Lambda runs."
  type        = number
  default     = 25
}

variable "throttle_burst_limit" {
  description = "Token bucket size for API Gateway throttling: how far above the steady rate a short burst can go."
  type        = number
  default     = 50
}

variable "lambda_reserved_concurrency" {
  description = "Maximum concurrent Lambda instances. Each holds up to db::MAX_CONNECTIONS Postgres connections, so this also caps load on Neon."
  type        = number
  default     = 10
}

variable "send_quota" {
  description = "Live emails each project may send per window. Exposed to the API Lambda as SEND_QUOTA."
  type        = number
  default     = 100

  validation {
    condition     = var.send_quota >= 1 && floor(var.send_quota) == var.send_quota
    error_message = "send_quota must be a positive whole number."
  }
}

variable "send_quota_window_secs" {
  description = "Length in seconds of the sliding window send_quota applies to. Exposed as SEND_QUOTA_WINDOW_SECS."
  type        = number
  default     = 3600

  validation {
    condition     = var.send_quota_window_secs >= 1 && floor(var.send_quota_window_secs) == var.send_quota_window_secs
    error_message = "send_quota_window_secs must be a positive whole number."
  }
}

variable "reputation_window_secs" {
  description = "Sliding window in seconds over which each project's bounce and complaint rates are measured."
  type        = number
  default     = 86400

  validation {
    condition     = var.reputation_window_secs >= 1 && floor(var.reputation_window_secs) == var.reputation_window_secs
    error_message = "reputation_window_secs must be a positive whole number."
  }
}

variable "reputation_min_sends" {
  description = "Recipients a project must have sent live email to in the window before its rates can pause sending."
  type        = number
  default     = 20

  validation {
    condition     = var.reputation_min_sends >= 1 && floor(var.reputation_min_sends) == var.reputation_min_sends
    error_message = "reputation_min_sends must be a positive whole number."
  }
}

variable "max_bounce_rate" {
  description = "Fraction of a project's recent live email recipients that may bounce before its sending is paused."
  type        = number
  default     = 0.05

  validation {
    condition     = var.max_bounce_rate > 0 && var.max_bounce_rate <= 1
    error_message = "max_bounce_rate must be in (0, 1]."
  }
}

variable "max_complaint_rate" {
  description = "Fraction of a project's recent live email recipients that may draw complaints before its sending is paused."
  type        = number
  default     = 0.01

  validation {
    condition     = var.max_complaint_rate > 0 && var.max_complaint_rate <= 1
    error_message = "max_complaint_rate must be in (0, 1]."
  }
}
