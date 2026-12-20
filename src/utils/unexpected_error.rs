// SPDX-License-Identifier: GPL-3.0-only
use thiserror::Error;

#[derive(Error, Debug)]
#[error("An unexpected error occurred{}", match msg {
    Some(msg) => format!(", unexpected because: '{msg}'"),
    None => String::new(),
})]
pub struct UnexpectedError {
    #[source]
    source: Box<dyn std::error::Error>,

    msg: Option<String>,
}

pub trait Unexpected<T>: Sized {
    /// Converts an error into an `UnexpectedError`.
    fn unexpected(self) -> Result<T, UnexpectedError>;

    /// Converts an error into an `UnexpectedError`, with the given message.
    fn unexpected_with_msg(self, msg: &str) -> Result<T, UnexpectedError>;
}

impl<E: std::error::Error + 'static, T> Unexpected<T> for Result<T, E> {
    fn unexpected(self) -> Result<T, UnexpectedError> {
        self.map_err(|e| UnexpectedError {
            source: Box::new(e),
            msg: None,
        })
    }

    fn unexpected_with_msg(self, msg: &str) -> Result<T, UnexpectedError> {
        self.map_err(|e| UnexpectedError {
            source: Box::new(e),
            msg: Some(msg.to_string()),
        })
    }
}
