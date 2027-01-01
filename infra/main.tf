data "aws_caller_identity" "current" {}

locals {
  account_id = data.aws_caller_identity.current.account_id
}

# --- Execution role -----------------------------------------------------------

data "aws_iam_policy_document" "lambda_assume" {
  statement {
    actions = ["sts:AssumeRole"]

    principals {
      type        = "Service"
      identifiers = ["lambda.amazonaws.com"]
    }
  }
}

resource "aws_iam_role" "lambda_exec" {
  # The deploy role may only manage roles under the bedrock-lambda- prefix.
  name                 = "bedrock-lambda-${trimprefix(var.function_name, "bedrock-")}"
  assume_role_policy   = data.aws_iam_policy_document.lambda_assume.json
  permissions_boundary = "arn:aws:iam::${local.account_id}:policy/${var.lambda_boundary_name}"
}

resource "aws_iam_role_policy_attachment" "lambda_logs" {
  role       = aws_iam_role.lambda_exec.name
  policy_arn = "arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole"
}

# Any identity in this account/region: projects register their own domains at
# runtime, so identities can't be enumerated here. Ownership is checked in the API.
data "aws_iam_policy_document" "lambda_ses" {
  statement {
    sid = "SesIdentities"
    actions = [
      "ses:SendEmail",
      "ses:SendRawEmail",
      "ses:CreateEmailIdentity",
      "ses:GetEmailIdentity",
      "ses:DeleteEmailIdentity",
      "ses:PutEmailIdentityMailFromAttributes",
    ]
    resources = ["arn:aws:ses:${var.region}:${local.account_id}:identity/*"]
  }

  # SES also authorizes sends against the configuration set they name.
  statement {
    sid       = "SesConfigurationSet"
    actions   = ["ses:SendEmail", "ses:SendRawEmail"]
    resources = [aws_sesv2_configuration_set.main.arn]
  }
}

resource "aws_iam_role_policy" "lambda_ses" {
  name   = "ses"
  role   = aws_iam_role.lambda_exec.id
  policy = data.aws_iam_policy_document.lambda_ses.json
}

# --- Function -----------------------------------------------------------------

resource "aws_cloudwatch_log_group" "api" {
  name              = "/aws/lambda/${var.function_name}"
  retention_in_days = 14
}

resource "aws_lambda_function" "api" {
  function_name    = var.function_name
  role             = aws_iam_role.lambda_exec.arn
  runtime          = "provided.al2023"
  handler          = "bootstrap"
  architectures    = ["arm64"]
  filename         = var.lambda_zip
  source_code_hash = filebase64sha256(var.lambda_zip)
  memory_size      = 128
  timeout          = 10

  reserved_concurrent_executions = var.lambda_reserved_concurrency

  environment {
    variables = {
      DATABASE_URL           = var.database_url
      SES_CONFIGURATION_SET  = aws_sesv2_configuration_set.main.configuration_set_name
      SEND_QUOTA             = var.send_quota
      SEND_QUOTA_WINDOW_SECS = var.send_quota_window_secs
      REPUTATION_WINDOW_SECS = var.reputation_window_secs
      REPUTATION_MIN_SENDS   = var.reputation_min_sends
      MAX_BOUNCE_RATE        = var.max_bounce_rate
      MAX_COMPLAINT_RATE     = var.max_complaint_rate
      GITHUB_CLIENT_ID       = var.github_client_id
      GITHUB_CLIENT_SECRET   = var.github_client_secret
      GITHUB_REDIRECT_URL    = "https://${var.api_domain}/auth/callback"
      GITHUB_ORG             = var.github_org
      DASHBOARD_ORIGIN       = "https://${var.dashboard_domain}"
    }
  }

  depends_on = [
    aws_cloudwatch_log_group.api,
    aws_iam_role_policy_attachment.lambda_logs,
  ]
}

# --- HTTP API -----------------------------------------------------------------

resource "aws_apigatewayv2_api" "api" {
  name          = var.function_name
  protocol_type = "HTTP"
}

resource "aws_apigatewayv2_integration" "api" {
  api_id                 = aws_apigatewayv2_api.api.id
  integration_type       = "AWS_PROXY"
  integration_uri        = aws_lambda_function.api.invoke_arn
  payload_format_version = "2.0"
}

resource "aws_apigatewayv2_route" "default" {
  api_id    = aws_apigatewayv2_api.api.id
  route_key = "$default"
  target    = "integrations/${aws_apigatewayv2_integration.api.id}"
}

resource "aws_apigatewayv2_stage" "default" {
  api_id      = aws_apigatewayv2_api.api.id
  name        = "$default"
  auto_deploy = true

  # Global limit shared by all clients
  default_route_settings {
    throttling_rate_limit  = var.throttle_rate_limit
    throttling_burst_limit = var.throttle_burst_limit
  }
}

resource "aws_lambda_permission" "apigw" {
  statement_id  = "AllowAPIGatewayInvoke"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.api.function_name
  principal     = "apigateway.amazonaws.com"
  source_arn    = "${aws_apigatewayv2_api.api.execution_arn}/*"
}

# --- Custom domain ------------------------------------------------------------

# The certificate is requested and DNS-validated outside Terraform (validation
# CNAME is in the dns repo). Lookup only matches ISSUED certificates, so apply
# fails until validation completes.
data "aws_acm_certificate" "api" {
  domain      = var.api_domain
  most_recent = true
}

resource "aws_apigatewayv2_domain_name" "api" {
  domain_name = var.api_domain

  domain_name_configuration {
    certificate_arn = data.aws_acm_certificate.api.arn
    endpoint_type   = "REGIONAL"
    security_policy = "TLS_1_2"
  }
}

resource "aws_apigatewayv2_api_mapping" "api" {
  api_id      = aws_apigatewayv2_api.api.id
  domain_name = aws_apigatewayv2_domain_name.api.id
  stage       = aws_apigatewayv2_stage.default.id
}

# --- SES bounce/complaint feedback ---------------------------------------------

resource "aws_sesv2_configuration_set" "main" {
  configuration_set_name = "bedrock"
}

resource "aws_sns_topic" "ses_feedback" {
  name = "bedrock-ses-feedback"
}

data "aws_iam_policy_document" "ses_feedback_topic" {
  statement {
    actions   = ["sns:Publish"]
    resources = [aws_sns_topic.ses_feedback.arn]

    principals {
      type        = "Service"
      identifiers = ["ses.amazonaws.com"]
    }

    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [local.account_id]
    }

    condition {
      test     = "ArnLike"
      variable = "aws:SourceArn"
      values   = [aws_sesv2_configuration_set.main.arn]
    }
  }
}

resource "aws_sns_topic_policy" "ses_feedback" {
  arn    = aws_sns_topic.ses_feedback.arn
  policy = data.aws_iam_policy_document.ses_feedback_topic.json
}

resource "aws_sesv2_configuration_set_event_destination" "ses_feedback" {
  configuration_set_name = aws_sesv2_configuration_set.main.configuration_set_name
  event_destination_name = "ses-feedback"

  event_destination {
    enabled              = true
    matching_event_types = ["BOUNCE", "COMPLAINT"]

    sns_destination {
      topic_arn = aws_sns_topic.ses_feedback.arn
    }
  }

  depends_on = [aws_sns_topic_policy.ses_feedback]
}

resource "aws_iam_role" "ses_feedback" {
  name                 = "bedrock-lambda-ses-feedback"
  assume_role_policy   = data.aws_iam_policy_document.lambda_assume.json
  permissions_boundary = "arn:aws:iam::${local.account_id}:policy/${var.lambda_boundary_name}"
}

resource "aws_iam_role_policy_attachment" "ses_feedback_logs" {
  role       = aws_iam_role.ses_feedback.name
  policy_arn = "arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole"
}

resource "aws_cloudwatch_log_group" "ses_feedback" {
  name              = "/aws/lambda/bedrock-ses-feedback"
  retention_in_days = 14
}

resource "aws_lambda_function" "ses_feedback" {
  function_name    = "bedrock-ses-feedback"
  role             = aws_iam_role.ses_feedback.arn
  runtime          = "provided.al2023"
  handler          = "bootstrap"
  architectures    = ["arm64"]
  filename         = var.ses_feedback_lambda_zip
  source_code_hash = filebase64sha256(var.ses_feedback_lambda_zip)
  memory_size      = 128
  timeout          = 10

  # Each instance holds Postgres connections; a bounce burst shouldn't crowd out the API.
  reserved_concurrent_executions = 2

  environment {
    variables = {
      DATABASE_URL = var.database_url
    }
  }

  depends_on = [
    aws_cloudwatch_log_group.ses_feedback,
    aws_iam_role_policy_attachment.ses_feedback_logs,
  ]
}

resource "aws_lambda_permission" "sns" {
  statement_id  = "AllowSNSInvoke"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.ses_feedback.function_name
  principal     = "sns.amazonaws.com"
  source_arn    = aws_sns_topic.ses_feedback.arn
}

resource "aws_sns_topic_subscription" "ses_feedback" {
  topic_arn = aws_sns_topic.ses_feedback.arn
  protocol  = "lambda"
  endpoint  = aws_lambda_function.ses_feedback.arn

  depends_on = [aws_lambda_permission.sns]
}
