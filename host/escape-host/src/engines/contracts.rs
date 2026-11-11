//! Validation is declared by the driver's registry entry, not guessed from its provider.
use super::EngineChoice;
use crate::compat::contracts::Contract;

impl EngineChoice {
    pub fn contract(self) -> Option<&'static Contract> {
        self.0.program.as_ref()?.contract
    }

    pub fn program_env(self) -> Option<&'static str> {
        self.0.program.as_ref().map(|spec| spec.env)
    }
}
