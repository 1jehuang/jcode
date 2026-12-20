use super::*;

impl Registry {
    pub(crate) fn set_client_terminal_env(&self, env: Vec<(String, String)>) {
        *self
            .client_terminal_env
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = env;
    }

    pub(crate) fn client_terminal_env(&self) -> Vec<(String, String)> {
        self.client_terminal_env
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
