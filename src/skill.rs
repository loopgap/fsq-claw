//! Model-free CLI requests using the canonical facade and conversation consumer.

use std::sync::Arc;

use claw_api::{ChatRequest, ClawError, Provider, Response, SkillInvocation, StreamChunk};
use claw_runtime::{RuntimeController, RuntimeFacade, RuntimeServices};

use crate::cli::SkillAction;

struct NoModelProvider;

#[async_trait::async_trait]
impl Provider for NoModelProvider {
    fn name(&self) -> &'static str {
        "no-model"
    }
    fn supports_bounded_io(&self) -> bool {
        true
    }
    fn supports_request_cancellation(&self) -> bool {
        true
    }
    async fn is_available(&self) -> bool {
        false
    }
    async fn chat(&self, _: &ChatRequest) -> claw_api::Result<Response> {
        Err(ClawError::Provider(
            "this runtime accepts explicit skills only".into(),
        ))
    }
    async fn stream_chat(
        &self,
        _: &ChatRequest,
    ) -> claw_api::Result<
        Box<dyn futures::Stream<Item = claw_api::Result<StreamChunk>> + Send + Unpin>,
    > {
        Err(ClawError::Provider(
            "this runtime accepts explicit skills only".into(),
        ))
    }
    async fn warmup(&self) -> claw_api::Result<()> {
        Ok(())
    }
    async fn models(&self) -> claw_api::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

pub(crate) async fn run(action: SkillAction) -> anyhow::Result<()> {
    #[cfg(all(unix, feature = "headless"))]
    let action = match action {
        SkillAction::Preview {
            name,
            args,
            agent_id,
            socket,
            principal,
        } => {
            if args.len() > claw_api::host::HOST_REQUEST_BYTES {
                anyhow::bail!("skill arguments exceed the request limit");
            }
            let preview = claw_api::host::HostSkillPreview {
                agent_id,
                invocations: vec![SkillInvocation {
                    skill: name,
                    arguments: serde_json::from_str(&args)?,
                }],
            };
            return crate::host::preview_skill(socket, principal, preview).await;
        }
        action => action,
    };
    #[cfg(all(unix, feature = "headless"))]
    let SkillAction::Run {
        name,
        args,
        thread_id,
        request_id,
        #[cfg(feature = "device-bridge")]
        microduck_socket,
        #[cfg(feature = "device-bridge")]
        microduck_agent_socket,
        #[cfg(feature = "device-bridge")]
        allow_motion,
    } = action
    else {
        anyhow::bail!("unsupported skill operation");
    };
    #[cfg(not(all(unix, feature = "headless")))]
    let SkillAction::Run {
        name,
        args,
        thread_id,
        request_id,
        #[cfg(all(unix, feature = "device-bridge"))]
        microduck_socket,
        #[cfg(all(unix, feature = "device-bridge"))]
        microduck_agent_socket,
        #[cfg(all(unix, feature = "device-bridge"))]
        allow_motion,
    } = action;
    if args.len() > 256 * 1024 {
        anyhow::bail!("skill arguments exceed 256 KiB");
    }
    let invocation = SkillInvocation {
        skill: name.clone(),
        arguments: serde_json::from_str(&args)?,
    };
    claw_api::skill::validate_invocations(std::slice::from_ref(&invocation))?;
    let config = crate::commands::load_config()?;
    let profile = crate::commands::runtime_profile();
    #[cfg(all(unix, feature = "device-bridge"))]
    let services = match (microduck_socket, microduck_agent_socket) {
        (Some(health), Some(agent)) if allow_motion => {
            RuntimeServices::start_with_microduck_motion(&config, profile, health, agent).await?
        }
        (Some(health), None) => {
            RuntimeServices::start_with_microduck(&config, profile, health).await?
        }
        (None, None) => RuntimeServices::start(&config, profile).await?,
        _ => anyhow::bail!("motion requires explicit opt-in and both Microduck sockets"),
    };
    #[cfg(not(all(unix, feature = "device-bridge")))]
    let services = RuntimeServices::start(&config, profile).await?;
    let services = Arc::new(services);
    let provider: Arc<dyn Provider> = Arc::new(NoModelProvider);
    let factory = provider.clone();
    let controller = Arc::new(RuntimeController::new(
        claw_config::Config::standard_paths(&std::env::current_dir()?).local,
        config,
        provider,
        services.runtime_bindings(),
        Arc::new(move |_| Ok(factory.clone())),
    )?);
    let facade = RuntimeFacade::new(controller, services.clone());
    let result: anyhow::Result<()> = async {
        facade.initialize().await?;
        services
            .session_manager()
            .ensure_session(&thread_id, "CLI skills")
            .await?;
        let request_id = request_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        eprintln!("thread={thread_id} request={request_id}");
        crate::chat::run_facade_request(
            &facade,
            claw_api::CommandRequest {
                thread_id,
                request_id,
                user_message: format!("Run skill {name}"),
                snapshot_fingerprint: facade.current_snapshot().fingerprint.clone(),
                agent_id: None,
                input_parts: Vec::new(),
                skill_invocations: Some(vec![invocation]),
            },
            &mut std::io::stdin().lock(),
        )
        .await?;
        Ok(())
    }
    .await;
    let shutdown = facade.shutdown().await;
    match (result, shutdown) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(()), Err(error)) => Err(error.into()),
        (Err(error), Err(shutdown)) => Err(anyhow::anyhow!(
            "{error}; runtime shutdown failed: {shutdown}"
        )),
    }
}
