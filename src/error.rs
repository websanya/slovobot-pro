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

pub type AppResult<T> = Result<T, AppError>;
