<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.svg">
  <img src="docs/banner-light.svg" alt="Hack4Impact-UMD | bedrock" width="430">
</picture>

---

An API providing shared services for H4I projects:

* Transactional email (AWS SES)
* Project Analytics (coming soon...)
* Per-project API key authentication

Inspired by GT Bits of Good's [juno](https://github.com/GTBitsOfGood/juno).

## Usage Notes

### Email

Bedrock uses AWS SES to send email. It should only be used for transactional email (ie. email that is sent in response to a user action or event). Along with the standard restrictions enforced by AWS SES, the following quotas and limits are enforced on projects in order to preserve our sender reputation:
* Maximum Bounce Rate: Project sending is paused if it exceeds 5% bounced recipients within the last 24 hours (min 20 recipients)
* Maximum Complaint Rate: Project sending is paused if it exceeds 1% recipient complaints within the last 24 hours (min 20 recipients)
* Rate Limit: Projects are subject to a 100 emails per hour rate limit along with the SES global rate limit of 14 sends/sec across all projects

If your project is paused, the send request will return an HTTP 429 along with a `Retry-After` header indicating when it might be safe to try sending again. Your client should handle these errors to ensure mail is properly sent. If you need reliable high frequency sending, you should create your own outbox system with automatic retries on errors.

## Architecture

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-dark.svg">
  <img alt="Architecture diagram" src="docs/architecture-light.svg">
</picture>

`bedrock` is a modular monolith. Each service is a library crate in `crates/`. To add a service or binary, simply add another crate and expose its public API.

## Local development

### Prerequisites

* Rust (stable). Install it with [rustup](https://rustup.rs).
* cargo-lambda
* Docker (or Podman) with Compose
* sqlx-cli: `cargo install sqlx-cli --no-default-features --features rustls,postgres`
* Terraform 1.11 or later (only if you need to modify AWS infra)

### Quick start

This project supports [`kickstart`](https://github.com/rk234/kickstart). After creating a `.env` based on `.env.example`, run:

```sh
kickstart up
```

This starts the local postgres DB with docker compose and lambda emulator. The API should be accessible on `localhost:9000`.

Alternatively, you can start the db and lambda separately by reading the `kickstart.toml` file.

Add migrations with `sqlx migrate add -r --source crates/db/migrations <name>`. Run `cargo test` to apply them to a
scratch database.

#### AWS Emulator

To develop locally against the AWS emulator, use the `scripts/dev-emulator.sh` script. Tests that require the emulator will be skipped unless you use this script.

## Deployment

Pushes to main trigger deployments automatically with Terraform. See the deploy GitHub action for details.

### Bootstrap AWS setup

Do this once per AWS account. If you are reading this on the main repo, you can ignore.

1. With admin AWS credentials, create the state bucket, GitHub OIDC provider and deploy role:
   ```sh
   terraform -chdir=infra/bootstrap init
   terraform -chdir=infra/bootstrap apply
   ```
   If the account already has a GitHub OIDC provider, add `-var create_oidc_provider=false`. Bootstrap state is
   local only (`infra/bootstrap/terraform.tfstate`), so back it up.
2. In GitHub, create a `production` environment limited to `main`. Give it a variable `AWS_DEPLOY_ROLE_ARN` set to the
   `deploy_role_arn` output. Also give it a secret `DATABASE_URL` set to the Neon **direct** (non-pooler) connection
   string. The deploy job uses it to run migrations. Add a secret `DATABASE_POOLED_URL` set to the Neon **pooled**
   connection string. The Lambda uses it at runtime.
