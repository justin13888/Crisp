//! What `crisp_status` reports.

use crisp_core::model::recipe::{AllergenCode, CourseCode, DietCode};
use crisp_core::render::units::accepted_words;

use super::Authoring;
use super::views::{StatusOutput, Vocabulary};
use crate::gateway::SignInState;
use crate::signer::SignerError;

fn wire_codes<T: serde::Serialize>(codes: &[T]) -> Vec<String> {
    codes
        .iter()
        .filter_map(|c| serde_json::to_value(c).ok()?.as_str().map(str::to_owned))
        .collect()
}

impl Authoring {
    /// `crisp_status`. With a key that unlocks, it also asks the server
    /// whether this machine may sign in, so an approval it waits for shows
    /// before anything is published.
    pub async fn status(&self) -> StatusOutput {
        let unlocked = self.signer.unlock().await;
        let user_id = unlocked.and_then(|s| s.user_id().map_err(|e| SignerError(e.to_string())));
        let (user_id, signer_problem) = match user_id {
            Ok(uid) => (Some(uid.0), None),
            Err(e) => (None, Some(e.0)),
        };
        let SignInState { pending, problem } = match user_id {
            Some(_) => self.gateway.sign_in_state().await,
            None => SignInState::default(),
        };
        StatusOutput {
            user_id,
            signer_problem,
            display_name: self.display_name.clone(),
            library: self.library.location(),
            server: self.gateway.url(),
            pending_approval: pending,
            server_problem: problem,
            vocabulary: Vocabulary {
                course: wire_codes(CourseCode::ALL),
                diet: wire_codes(DietCode::ALL),
                allergens: wire_codes(AllergenCode::ALL),
                // Catalogue words the amount parser converts and scales;
                // any other word (`3 cloves`) is a counted annotation.
                units: accepted_words().into_iter().map(str::to_owned).collect(),
            },
        }
    }
}
