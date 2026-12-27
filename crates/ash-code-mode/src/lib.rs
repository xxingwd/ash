//! A fresh QuickJS runtime per invocation. Only plain data crosses the worker boundary.
mod scheduled;
mod state;
use ash_core::{
    CancellationToken, PartId, SessionId, ToolContext, ToolDefinition, ToolError, ToolInvoker,
    ToolOutput, TurnId,
};
use futures::{stream::FuturesUnordered, StreamExt};
use rquickjs::{
    function::MutFn, CatchResultExt, Context, Ctx, Exception, Function, Promise, Runtime,
};
pub use scheduled::{run_scheduled, ExecCommandOutput, ScheduledInvoker, ScheduledOutput};
pub use state::Store;
use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc as async_channel;

const MAX_CALLS: u32 = 64;
const MAX_INPUT: usize = 1024 * 1024;
const MAX_OUTPUT: usize = 64 * 1024;
const MEMORY: usize = 32 * 1024 * 1024;

// Leave blocking workers available for nested filesystem and process tools.
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

#[derive(Clone, Copy)]
enum Mode {
    Full,
    Scheduled,
}

pub const NAME: &str = "exec";

pub fn definition() -> ToolDefinition {
    ToolDefinition {
        name: NAME.into(),
        description: "Run JavaScript in a fresh QuickJS runtime. Discover tools with text(ALL_TOOLS.map(t => t.name)), then inspect ALL_TOOLS entries for description, parameters_schema and optional output_schema. Call await tools[name](args) for a structured value when the tool declares JSON output, otherwise a result with .text and .attachments. Failures reject. Await all calls, including Promise.all for independent work. Use text(value) and image(attachmentOrDataUrl) for results. store(key, jsonValue) and load(key) share JSON across calls in this session. exit() ends the current script or callback. notify(value) queues an immediate message for the model. background(async () => { ... }) schedules work after foreground success. Up to 8 callbacks run in order, each automatically sends one result or failure. No polling needed. No Node APIs, imports or timers. Up to 64 calls and 64 KiB printed per script.".into(),
        output_schema: None,
        parameters_schema: serde_json::json!({
            "type": "object", "properties": {"code": {"type": "string"}},
            "required": ["code"], "additionalProperties": false
        }),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    code: String,
}

enum Request {
    Call {
        id: u32,
        name: String,
        arguments: String,
    },
    Notify(String),
    Continue(Result<ToolOutput, ToolError>),
}

type Reply = (u32, Result<String, String>);

/// Ownership passes to the execution's task set only when callbacks remain.
pub struct Script {
    parent: ToolContext,
    requests: async_channel::UnboundedReceiver<Request>,
    reply: mpsc::Sender<Reply>,
    worker: tokio::task::JoinHandle<Result<ToolOutput, ToolError>>,
    more: bool,
}

impl Drop for Script {
    fn drop(&mut self) {
        self.parent.cancellation.cancel();
    }
}

impl Script {
    pub async fn start(
        context: ToolContext,
        input: serde_json::Value,
        invoker: &dyn ToolInvoker,
        store: Store,
    ) -> Result<Self, ToolError> {
        let Arguments { code } = serde_json::from_value(input)
            .map_err(|err| ToolError::Execution(format!("invalid exec arguments: {err}")))?;
        Self::start_with(context, code, invoker, store, Mode::Full).await
    }

    pub(crate) async fn start_scheduled(
        cancel: CancellationToken,
        code: String,
        invoker: &dyn ToolInvoker,
        store: Store,
    ) -> Result<Self, ToolError> {
        let context = ToolContext {
            session_id: SessionId::new(),
            turn_id: TurnId::new(),
            part_id: PartId::new(),
            cancellation: cancel,
            deadline: None,
        };
        Self::start_with(context, code, invoker, store, Mode::Scheduled).await
    }

    async fn start_with(
        context: ToolContext,
        code: String,
        invoker: &dyn ToolInvoker,
        store: Store,
        mode: Mode,
    ) -> Result<Self, ToolError> {
        let slot = context.run(WORKERS.acquire()).await?.map_err(error)?;
        let catalog = serde_json::to_string(&invoker.definitions()).map_err(error)?;
        let (send, requests) = async_channel::unbounded_channel::<Request>();
        let (reply, replies) = mpsc::channel();
        let parent = ToolContext {
            cancellation: context.cancellation.child_token(),
            ..context
        };
        let worker_context = parent.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            run(worker_context, code, catalog, send, replies, store, mode)
        });
        Ok(Self {
            parent,
            requests,
            reply,
            worker,
            more: true,
        })
    }

    pub fn has_more(&self) -> bool {
        self.more
    }

    /// Service all calls for one foreground or background result.
    pub async fn next(&mut self, invoker: &dyn ToolInvoker) -> Result<ToolOutput, ToolError> {
        if !self.more {
            return Err(error("script already finished"));
        }
        self.more = false;
        let parent = &self.parent;
        let mut calls = FuturesUnordered::new();
        let result = loop {
            tokio::select! {
                Some(result) = calls.next() => {
                    let _ = self.reply.send(result);
                }
                request = self.requests.recv() => match request {
                    Some(Request::Call { id, name, arguments }) => {
                        calls.push(invoke(invoker, parent, id, name, arguments));
                    }
                    Some(Request::Notify(text)) => {
                        if let Err(err) = invoker.notify(parent.part_id, text).await {
                            break Err(err);
                        }
                    }
                    Some(Request::Continue(output)) => {
                        self.more = true;
                        return output;
                    }
                    None => break (&mut self.worker).await.map_err(error)?,
                }
            }
        };
        parent.cancellation.cancel();
        while calls.next().await.is_some() {}
        if !self.worker.is_finished() {
            let _ = (&mut self.worker).await;
        }
        result
    }
}

async fn invoke(
    invoker: &dyn ToolInvoker,
    parent: &ToolContext,
    id: u32,
    name: String,
    arguments: String,
) -> Reply {
    let result = async {
        let input = serde_json::from_str(&arguments).map_err(error)?;
        let output = invoker.invoke(parent, &name, input).await?;
        match output.format {
            ash_core::ToolOutputFormat::Json => Ok(output.text),
            ash_core::ToolOutputFormat::Text => serde_json::to_string(&output).map_err(error),
        }
    }
    .await;
    (id, result.map_err(|err| err.to_string()))
}

fn error(err: impl std::fmt::Display) -> ToolError {
    ToolError::Execution(format!("JavaScript: {err}"))
}

fn run(
    context: ToolContext,
    code: String,
    catalog: String,
    send: async_channel::UnboundedSender<Request>,
    replies: mpsc::Receiver<Reply>,
    store: Store,
    mode: Mode,
) -> Result<ToolOutput, ToolError> {
    let deadline = match mode {
        Mode::Full => Some(context.require_deadline()?),
        Mode::Scheduled => context.deadline,
    };
    let token = context.cancellation.clone();
    let runtime = Runtime::new().map_err(error)?;
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(512 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        token.is_cancelled() || deadline.is_some_and(|deadline| Instant::now() >= deadline)
    })));
    let js = Context::full(&runtime).map_err(error)?;
    let result = js.with(|ctx| {
        evaluate(
            &ctx,
            &context,
            Evaluate {
                code,
                catalog,
                send,
                replies,
                store,
                mode,
            },
        )
        .catch(&ctx)
        .map_err(error)
    });
    if context.cancellation.is_cancelled() {
        Err(ToolError::Cancelled)
    } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Err(ToolError::DeadlineExceeded)
    } else {
        result
    }
}

struct Evaluate {
    code: String,
    catalog: String,
    send: async_channel::UnboundedSender<Request>,
    replies: mpsc::Receiver<Reply>,
    store: Store,
    mode: Mode,
}

fn evaluate<'js>(
    ctx: &Ctx<'js>,
    context: &ToolContext,
    args: Evaluate,
) -> rquickjs::Result<ToolOutput> {
    let Evaluate {
        code,
        catalog,
        send,
        replies,
        store,
        mode,
    } = args;
    let scheduled = matches!(mode, Mode::Scheduled);
    let sent = Rc::new(std::cell::Cell::new(0));
    let counter = sent.clone();
    let mut bytes = 0;
    let requests = send.clone();
    let submit = Function::new(
        ctx.clone(),
        MutFn::new(move |ctx: Ctx<'js>, name: String, arguments: String| {
            bytes += arguments.len() + name.len();
            let id = counter.get();
            if id >= MAX_CALLS || bytes > MAX_INPUT {
                return Err(Exception::throw_message(
                    &ctx,
                    "nested tool call limit exceeded",
                ));
            }
            requests
                .send(Request::Call {
                    id,
                    name,
                    arguments,
                })
                .map_err(|_| Exception::throw_message(&ctx, "tool host closed"))?;
            counter.set(id + 1);
            Ok(id)
        }),
    )?;
    let output = Rc::new(RefCell::new(state::Output::default()));
    let buffer = output.clone();
    let publish = Function::new(ctx.clone(), move |ctx: Ctx<'js>, text: String| {
        buffer
            .borrow_mut()
            .text(text)
            .map_err(|err| Exception::throw_message(&ctx, err))
    })?;
    let images = output.clone();
    let attach = Function::new(ctx.clone(), move |ctx: Ctx<'js>, value: String| {
        if scheduled {
            return Err(Exception::throw_message(
                &ctx,
                "image is not available in scheduled scripts",
            ));
        }
        images
            .borrow_mut()
            .image(value)
            .map_err(|err| Exception::throw_message(&ctx, err))
    })?;
    let values = store.clone();
    let save = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, key: String, value: String| {
            values
                .put(key, value)
                .map_err(|err| Exception::throw_message(&ctx, err))
        },
    )?;
    let read = Function::new(ctx.clone(), move |key: String| store.get(key))?;
    let notifications = send.clone();
    let budget = output.clone();
    let mut count = 0;
    let notify = Function::new(
        ctx.clone(),
        MutFn::new(move |ctx: Ctx<'js>, text: String| {
            if text.trim().is_empty() || count >= MAX_CALLS {
                return Err(Exception::throw_message(
                    &ctx,
                    "empty notification or notification limit exceeded",
                ));
            }
            if !scheduled {
                budget
                    .borrow_mut()
                    .charge(text.len())
                    .map_err(|err| Exception::throw_message(&ctx, err))?;
            }
            count += 1;
            notifications
                .send(Request::Notify(text))
                .map_err(|_| Exception::throw_message(&ctx, "tool host closed"))
        }),
    )?;
    let factory: Function = ctx.eval(include_str!("bootstrap.js"))?;
    let pair: rquickjs::Array = factory.call((
        code,
        catalog,
        vec![submit, publish, attach, save, read, notify],
        scheduled,
    ))?;
    let mut script: Promise = pair.get(0)?;
    let settle: Function = pair.get(1)?;
    let next: Option<Function> = if scheduled { None } else { Some(pair.get(2)?) };
    let mut received = 0;
    loop {
        match script.finish::<Option<String>>() {
            Ok(failure) if received == sent.get() => {
                let result = output.borrow_mut().take();
                let Some(next) = &next else {
                    return failure.map_or(Ok(result), |message| {
                        Err(Exception::throw_message(ctx, &message))
                    });
                };
                let Some(start) = next.call::<_, Option<Function>>(())? else {
                    return failure.map_or(Ok(result), |message| {
                        Err(Exception::throw_message(ctx, &message))
                    });
                };
                send.send(Request::Continue(
                    failure.map_or(Ok(result), |message| Err(error(message))),
                ))
                .map_err(|_| Exception::throw_message(ctx, "tool host closed"))?;
                script = start.call(())?;
                continue;
            }
            Ok(_) => {
                return Err(Exception::throw_message(
                    ctx,
                    "await all tool calls before returning",
                ))
            }
            Err(rquickjs::Error::WouldBlock) if sent.get() == received => {
                return Err(Exception::throw_message(
                    ctx,
                    "promise cannot make progress",
                ));
            }
            Err(rquickjs::Error::WouldBlock) => {}
            Err(err) => return Err(err),
        }
        match replies.recv_timeout(Duration::from_millis(25)) {
            Ok((id, result)) => {
                received += 1;
                let ok = result.is_ok();
                settle.call::<_, ()>((id, ok, result.unwrap_or_else(|err| err)))?;
            }
            Err(mpsc::RecvTimeoutError::Timeout)
                if !context.cancellation.is_cancelled()
                    && context.deadline.is_none_or(|time| Instant::now() < time) => {}
            Err(_) => return Err(Exception::throw_message(ctx, "tool host stopped")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{CancellationToken, PartId, SessionId, TurnId};

    #[test]
    fn deadline_interrupts_computation_and_pending_tool_replies() {
        for code in ["while (true) {}", "await tools.slow()"] {
            let context = ToolContext {
                session_id: SessionId::new(),
                turn_id: TurnId::new(),
                part_id: PartId::new(),
                cancellation: CancellationToken::new(),
                deadline: Some(Instant::now() + Duration::from_millis(50)),
            };
            let (send, mut requests) = async_channel::unbounded_channel();
            let (_reply, replies) = mpsc::channel();
            let result = run(
                context,
                code.into(),
                r#"[{"name":"slow"}]"#.into(),
                send,
                replies,
                Store::default(),
                Mode::Full,
            );
            assert!(matches!(result, Err(ToolError::DeadlineExceeded)));
            if code.starts_with("await") {
                assert!(
                    matches!(requests.try_recv().unwrap(),Request::Call{name,..} if name=="slow")
                );
            }
        }
    }
}
