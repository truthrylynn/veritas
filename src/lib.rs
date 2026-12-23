//! `veritas` — lightweight agent orchestration library and CLI.

pub mod agent;
pub mod cancel;
pub mod cli;
pub mod dag;
pub mod error;
pub mod event;
pub mod model;
pub mod orchestrator;
pub mod store;
pub mod template;

pub use agent::{
    AgentRegistry, AgentRequest, AgentResponse, AgentRunner, HttpLlmAgent, SubprocessJsonRpcAgent,
};
pub use cancel::CancelToken;
pub use error::{AgentError, StoreError, TemplateError, ValidationError, VeritasError};
pub use event::{EventBus, EventEnvelope, EventSink, RunEvent};
pub use model::*;
pub use orchestrator::{Orchestrator, ResumeOptions, RunOptions};
pub use store::RunStore;
