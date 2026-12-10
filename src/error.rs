use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("telegram error: {0}")]
    Telegram(#[from] teloxide::RequestError),
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("render error: {0}")]
    Render(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("external error: {0}")]
    Other(#[from] anyhow::Error),
}

impl AppError {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Database(_) => "database",
            Self::Telegram(_) => "telegram",
            Self::Http(_) => "http",
            Self::Render(_) => "render",
            Self::Config(_) => "config",
            Self::Other(_) => "other",
        }
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::AppError;

    #[tokio::test]
    async fn error_kinds_cover_all_variants() {
        let http = reqwest::Client::new()
            .get("invalid URL")
            .send()
            .await
            .unwrap_err();
        let errors = [
            (AppError::Database(sqlx::Error::RowNotFound), "database"),
            (
                AppError::Telegram(teloxide::RequestError::RetryAfter(
                    teloxide::types::Seconds::from_seconds(1),
                )),
                "telegram",
            ),
            (AppError::Http(http), "http"),
            (AppError::Render(String::new()), "render"),
            (AppError::Config(String::new()), "config"),
            (AppError::Other(anyhow::anyhow!("test")), "other"),
        ];
        for (error, kind) in errors {
            assert_eq!(error.kind_str(), kind);
        }
    }
}
