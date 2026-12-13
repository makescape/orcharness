//! Validation is declared by the driver's registry entry, not guessed from its provider.
use super::EngineChoice;
use crate::compat::contracts::Contract;

impl EngineChoice {
    /// Returns the model-free validation contract when the engine defines one.
    pub fn contract(self) -> Option<&'static Contract> {
        self.0.program.as_ref()?.contract
    }

    /// Returns the environment variable used to select the program under validation.
    pub fn program_env(self) -> Option<&'static str> {
        self.0.program.as_ref().map(|spec| spec.env)
    }
}
