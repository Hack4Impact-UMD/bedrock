use analytics::AnalyticsError;
use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use courier::CourierError;
use identity::IdentityError;
use serde::Serialize;
use utoipa::ToSchema;

/// Body returned for client errors.
#[derive(Serialize, ToSchema)]
pub struct ErrorBody {
    pub error: String,
}

pub enum ApiError {
    Identity(IdentityError),
    Courier(CourierError),
    Analytics(AnalyticsError),
    NotLoggedIn,
    ForbiddenOrigin,
    Session,
}

impl From<IdentityError> for ApiError {
    fn from(err: IdentityError) -> Self {
        Self::Identity(err)
    }
}

impl From<CourierError> for ApiError {
    fn from(err: CourierError) -> Self {
        Self::Courier(err)
    }
}

impl From<AnalyticsError> for ApiError {
    fn from(err: AnalyticsError) -> Self {
        Self::Analytics(err)
    }
}

impl ApiError {
    fn status(&self) -> StatusCode {
        match self {
            Self::Identity(err) => match err {
                IdentityError::InvalidKey | IdentityError::Revoked => StatusCode::UNAUTHORIZED,
                IdentityError::KeyNotFound | IdentityError::ProjectNotFound => {
                    StatusCode::NOT_FOUND
                }
                IdentityError::SlugTaken => StatusCode::CONFLICT,
                IdentityError::InvalidSlug => StatusCode::UNPROCESSABLE_ENTITY,
                IdentityError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            },
            ApiError::Courier(err) => match err {
                CourierError::InvalidAddress(_) => StatusCode::BAD_REQUEST,
                CourierError::InvalidDomain(_) => StatusCode::UNPROCESSABLE_ENTITY,
                CourierError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
                CourierError::NotFound => StatusCode::NOT_FOUND,
                CourierError::Taken => StatusCode::CONFLICT,
                CourierError::QuotaExceeded { .. } | CourierError::ReputationPaused { .. } => {
                    StatusCode::TOO_MANY_REQUESTS
                }
                CourierError::Provider(provider_error) => match provider_error {
                    courier::ProviderError::AlreadyExists => StatusCode::CONFLICT,
                    courier::ProviderError::Rejected(_) => StatusCode::UNPROCESSABLE_ENTITY,
                    courier::ProviderError::NotFound => StatusCode::NOT_FOUND,
                    _ => StatusCode::INTERNAL_SERVER_ERROR,
                },
                CourierError::Throttled { .. } => StatusCode::TOO_MANY_REQUESTS,
            },
            Self::Analytics(err) => match err {
                AnalyticsError::InvalidBatchSize
                | AnalyticsError::InvalidEvent { .. }
                | AnalyticsError::InvalidRange
                | AnalyticsError::RangeTooLong
                | AnalyticsError::UnsupportedValue(_) => StatusCode::UNPROCESSABLE_ENTITY,
                AnalyticsError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            },
            Self::NotLoggedIn => StatusCode::UNAUTHORIZED,
            Self::ForbiddenOrigin => StatusCode::FORBIDDEN,
            Self::Session => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status();
        // Server errors keep their details out of the response.
        if status.is_server_error() {
            return status.into_response();
        }

        let error = match &self {
            Self::Identity(err) => err.to_string(),
            Self::Courier(err) => err.to_string(),
            Self::Analytics(err) => err.to_string(),
            Self::NotLoggedIn => "not logged in".to_owned(),
            Self::ForbiddenOrigin => "origin not allowed".to_owned(),
            Self::Session => "session error".to_owned(),
        };
        let mut res = (status, Json(ErrorBody { error })).into_response();
        if let Self::Courier(
            CourierError::QuotaExceeded { retry_after }
            | CourierError::ReputationPaused { retry_after }
            | CourierError::Throttled { retry_after },
        ) = self
        {
            res.headers_mut()
                .insert(header::RETRY_AFTER, retry_after.into());
        }
        res
    }
}
