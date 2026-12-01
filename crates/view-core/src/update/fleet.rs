//! Agent events on their way to the conversation they belong to.

use crate::model::Model;
use crate::msg::Effect;
use crate::native::ai_event::{AgentId, AiEvent};

use super::ai::on_ai_event;

/// Folds `event` from `agent` into the conversation in front when `agent`
/// is the focused session, and drops it otherwise.
pub(super) fn on_agent_event(model: &mut Model, agent: AgentId, event: AiEvent) -> Vec<Effect> {
    if agent != model.fleet().focused() {
        return Vec::new();
    }
    on_ai_event(model, agent, event)
}
