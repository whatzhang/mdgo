//! 工具并行调度器——对齐 DeepSeek Harness `tool-calls.ts`（exclusive barrier + 有界滚动池 +
//! 模型序提交）。
//!
//! 两阶段：
//! 1. **ordered pre**：按模型序依次跑 Hook 的 `on_tool_call` 裁决（技能门禁/审批/熔断），
//!    任一返回 Skip 即短路，结果以错误形式回填（不执行）；
//! 2. **concurrent execute**：通过裁决的调用按 `concurrency_safe` 分组——exclusive 单独成
//!    屏障串行；concurrency_safe 调用走 `Semaphore + tokio::spawn + FuturesUnordered`
//!    真并行滚动池——结果**严格按模型序**提交（`out[i]` 按下标填充，顺序天然保持）。
//!
//! 取消：取消后未启动的调用产出 `ToolError::Cancelled` 结果（保回放完整），已启动的
//! drain 到 quiescence（工具尊重 `ctx.cancel`）。

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::hooks::{HookCtx, LoopHook, ToolDecision};
use super::tool::{ToolError, ToolEventSink, ToolRegistry, ToolResult, ToolRunContext, ToolSpec, DEFAULT_TOOL_TIMEOUT_MS};
use crate::core::validation::JsonSchemaValidator;
use super::types::ToolCall;

/// 一次工具执行的完整记录（调用 + 结果，模型序）。
#[derive(Debug, Clone)]
pub struct ToolExecution {
    pub call: ToolCall,
    pub result: ToolResult,
}

/// 有界并行的默认上限（知识库工具以 I/O 为主，取 8 与 DSH 的默认并行度接近）。
pub const DEFAULT_MAX_PARALLEL: usize = 8;

/// 取消安全：调度器 future 被 drop 时先取消每个调用的子令牌，再 abort 已 spawn 的任务。
///
/// 必须同时保存子令牌：仅 abort 外层 async 任务不会取消工具内部通过 `ctx.cancel`
/// 启动的阻塞任务（例如 grep 的 spawn_blocking），它们会继续跑完。
struct AbortOnDrop(Vec<(CancellationToken, tokio::task::AbortHandle)>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for (cancel, handle) in &self.0 {
            cancel.cancel();
            handle.abort();
        }
    }
}

/// 顺序执行分支的取消保护：future 被 drop 时同样取消当前调用的子令牌。
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// 执行一批工具调用（`calls` 为模型序）。
pub async fn execute_tool_calls(
    tools: Arc<dyn ToolRegistry>,
    calls: Vec<ToolCall>,
    hooks: &[Arc<dyn LoopHook>],
    hook_ctx: &HookCtx,
    request_id: &str,
    cancel: CancellationToken,
    sink: Arc<dyn ToolEventSink>,
    max_parallel: usize,
) -> Vec<ToolExecution> {
    let n = calls.len();
    let mut out: Vec<Option<ToolExecution>> = vec![None; n];
    // 参数只解析一次，Hook 裁决与执行器复用同一份参数，避免审批/门禁与执行看到不同参数。
    let parsed_args: Vec<Value> = calls.iter().map(|c| parse_args(&c.arguments)).collect();

    // ── Phase 1：ordered pre（Hook 裁决，模型序短路）──
    let mut decisions: Vec<ToolDecision> = Vec::with_capacity(n);
    let mut cancelled_during_hooks = false;
    for (idx, call) in calls.iter().enumerate() {
        if cancelled_during_hooks {
            decisions.push(ToolDecision::Skip("任务已取消".into()));
            continue;
        }
        let args = &parsed_args[idx];
        let mut decision = ToolDecision::Run;
        for h in hooks {
            // 审批等待可能持续到用户停止任务；必须让取消信号打断 Hook 等待，
            // 由 ApprovalTransport 的 RAII 清理挂起表，而不是等到用户响应。
            let hook_decision = tokio::select! {
                _ = cancel.cancelled() => {
                    cancelled_during_hooks = true;
                    ToolDecision::Skip("任务已取消".into())
                }
                d = h.on_tool_call(hook_ctx, &call.id, &call.name, args) => d,
            };
            match hook_decision {
                ToolDecision::Skip(reason) => {
                    decision = ToolDecision::Skip(reason);
                    break;
                }
                ToolDecision::Run => {}
            }
        }
        decisions.push(decision);
    }

    // ── Phase 2a：Skip 调用立即回填（模型序）──
    for (i, call) in calls.iter().enumerate() {
        if let ToolDecision::Skip(reason) = &decisions[i] {
            out[i] = Some(blocked_execution(call, reason, &sink));
        }
    }

    // ── Phase 2b：通过裁决的调用按并发安全分组 → 有界并行 → 模型序提交 ──
    let run_indices: Vec<usize> = (0..n).filter(|&i| matches!(decisions[i], ToolDecision::Run)).collect();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for &i in &run_indices {
        let safe = tool_concurrency_safe(tools.as_ref(), &calls[i].name);
        let can_join = groups
            .last()
            .is_some_and(|g| tool_concurrency_safe(tools.as_ref(), &calls[*g.first().unwrap_or(&i)].name));
        if safe && can_join {
            groups.last_mut().expect("last 存在").push(i);
        } else {
            groups.push(vec![i]);
        }
    }
    for group in groups {
        let safe_group = group.first().is_some_and(|&i| {
            tool_concurrency_safe(tools.as_ref(), &calls[i].name)
        });
        if !safe_group {
            // exclusive 屏障：写工具逐个执行，绝不与其它工具重叠。
            for &i in &group {
                // 执行点复核：此前 Phase 1 可能为后续调用等待过审批，权限/目标文件
                // 可能已经变化；必须在紧邻 tool.execute 前再次让 Hook 裁决。
                let pre = before_execute_hooks(hooks, hook_ctx, &calls[i], &parsed_args[i]).await;
                if let ToolDecision::Skip(reason) = pre {
                    out[i] = Some(blocked_execution(&calls[i], &reason, &sink));
                    continue;
                }
                let call_cancel = cancel.child_token();
                let _call_guard = CancelOnDrop(call_cancel.clone());
                let result = run_one(
                    tools.clone(),
                    calls[i].clone(),
                    parsed_args[i].clone(),
                    request_id.to_string(),
                    call_cancel,
                    sink.clone(),
                )
                .await;
                out[i] = Some(result);
            }
            continue;
        }
        // 有界**滚动**池 + 真正并行执行：
        // - 每个调用 spawn 成独立任务，文件读/解析这类阻塞在工作线程上的工具也可并行推进
        //   （旧实现所有 future 在同一个任务里 poll，同步文件 I/O 会互相串行）；
        // - Semaphore 限制同时在跑的数量，一个完成立即释放名额给下一个（不是 chunks 分窗）；
        // - 结果仍按模型序回填到 out[i]。
        let limit = max_parallel.max(1);
        let semaphore = Arc::new(Semaphore::new(limit));
        let mut pending = FuturesUnordered::new();
        let mut abort_guard = AbortOnDrop(Vec::new());
        let hooks_owned: Vec<Arc<dyn LoopHook>> = hooks.iter().cloned().collect();
        for i in group {
                let call = calls[i].clone();
                let args = parsed_args[i].clone();
                let task_tools = tools.clone();
            let task_sink = sink.clone();
            let task_cancel = cancel.child_token();
            let run_cancel = task_cancel.clone();
            let task_request_id = request_id.to_string();
            let task_semaphore = semaphore.clone();
            let task_hooks = hooks_owned.clone();
            let task_hook_ctx = hook_ctx.clone();
                let handle = tokio::spawn(async move {
                let _permit = task_semaphore
                    .acquire_owned()
                    .await
                    .expect("工具并行信号量不会关闭");
                    let pre = before_execute_hooks(&task_hooks, &task_hook_ctx, &call, &args).await;
                    if let ToolDecision::Skip(reason) = pre {
                        blocked_execution(&call, &reason, &task_sink)
                    } else {
                        run_one(task_tools, call, args, task_request_id, run_cancel, task_sink).await
                    }
            });
            abort_guard.0.push((task_cancel, handle.abort_handle()));
            pending.push(async move { (i, handle.await) });
        }
        while let Some((i, joined)) = pending.next().await {
            match joined {
                Ok(execution) => out[i] = Some(execution),
                Err(join_err) => {
                    let call = calls[i].clone();
                    let content = format!("工具执行任务异常中止: {join_err}");
                    sink.on_result(&call.id, &call.name, false, &content, Some(&content));
                    sink.on_metric(&call.id, &call.name, false, 0, Some("internal"));
                    out[i] = Some(ToolExecution {
                        call: call.clone(),
                        result: ToolResult {
                            call_id: call.id,
                            content,
                            is_error: true,
                        },
                    });
                }
            }
        }
    }

    out.into_iter().map(|o| o.expect("每个调用必已填充")).collect()
}

/// 工具被 Hook 在执行点拦截时的统一结果（模型可见错误 + 轨迹/指标）。
fn blocked_execution(call: &ToolCall, reason: &str, sink: &Arc<dyn ToolEventSink>) -> ToolExecution {
    let content = format!("（被拦截）{reason}");
    sink.on_result(&call.id, &call.name, false, &content, Some(&content));
    sink.on_metric(&call.id, &call.name, false, 0, Some("blocked"));
    ToolExecution {
        call: call.clone(),
        result: ToolResult {
            call_id: call.id.clone(),
            content,
            is_error: true,
        },
    }
}

/// 执行点二次裁决：全部 `on_tool_call` 完成后、真正 `tool.execute` 前依次运行 Hook。
async fn before_execute_hooks(
    hooks: &[Arc<dyn LoopHook>],
    hook_ctx: &HookCtx,
    call: &ToolCall,
    args: &Value,
) -> ToolDecision {
    for h in hooks {
        if let ToolDecision::Skip(reason) =
            h.before_execute(hook_ctx, &call.id, &call.name, args).await
        {
            return ToolDecision::Skip(reason);
        }
    }
    ToolDecision::Run
}

/// 执行单个调用（Hook 已裁决为 Run）。
async fn run_one(
    tools: Arc<dyn ToolRegistry>,
    call: ToolCall,
    args: Value,
    request_id: String,
    cancel: CancellationToken,
    sink: Arc<dyn ToolEventSink>,
) -> ToolExecution {
    let args_preview = preview(&args);
    sink.on_call(&call.id, &call.name, &args_preview, &args);
    let metric_started = Instant::now();
    let elapsed_ms = || metric_started.elapsed().as_millis().min(u64::MAX as u128) as u64;

    let Some(tool) = tools.get(&call.name) else {
        let result = ToolResult {
            call_id: call.id.clone(),
            content: format!("工具不存在: {}", call.name),
            is_error: true,
        };
        sink.on_result(&call.id, &call.name, false, &result.content, Some(&result.content));
        sink.on_metric(&call.id, &call.name, false, elapsed_ms(), Some("not_found"));
        return ToolExecution { call, result };
    };

    let spec = tool.spec();
    // 单次调用使用子令牌：父链取消自动向下传播；工具超时时由本层取消子令牌，
    // 让配合的阻塞任务（如 grep 扫描）尽快退出，而不是在后台继续占用 CPU/磁盘。
    let call_cancel = cancel;
    let ctx = ToolRunContext {
        request_id: &request_id,
        call_id: &call.id,
        cancel: &call_cancel,
        sink: sink.as_ref(),
    };
    let outcome = match spec.timeout_ms {
        Some(t) => tokio::select! {
            _ = call_cancel.cancelled() => Err(ToolError::Cancelled),
            r = tokio::time::timeout(std::time::Duration::from_millis(t), tool.execute(args, &ctx)) => {
                match r {
                    Ok(Ok(v)) => Ok(v),
                    Ok(Err(e)) => Err(e),
                    Err(_) => {
                        call_cancel.cancel();
                        Err(ToolError::Timeout { timeout_ms: t })
                    }
                }
            }
        },
        None => tokio::select! {
            _ = call_cancel.cancelled() => Err(ToolError::Cancelled),
            r = tool.execute(args, &ctx) => r,
        },
    };

    match outcome {
        Ok(v) => {
            if let Err(msg) = validate_tool_output(spec, &v) {
                let call_id = call.id.clone();
                let content = format!("工具输出不符合 output_schema: {msg}");
                sink.on_result(&call_id, &call.name, false, &content, Some(&content));
                sink.on_metric(&call_id, &call.name, false, elapsed_ms(), Some("invalid_output"));
                return ToolExecution { call, result: ToolResult { call_id, content, is_error: true } };
            }
            let call_id = call.id.clone();
            let mut content = value_to_content(&v);
            if content.chars().count() > crate::core::r#loop::session::MAX_TOOL_RESULT_CHARS {
                crate::core::r#loop::spill::put(&call_id, &content);
                content.push_str(&format!(
                    "\n\n（完整输出可用 read_tool_output 读取，call_id=\"{}\"）",
                    call_id
                ));
            }
            let summary = preview(&v);
            sink.on_result(&call_id, &call.name, true, &summary, Some(&content));
            sink.on_metric(&call_id, &call.name, true, elapsed_ms(), None);
            ToolExecution {
                call,
                result: ToolResult { call_id, content, is_error: false },
            }
        }
        Err(e) => {
            let call_id = call.id.clone();
            let error_code = tool_error_code(&e);
            let msg = e.to_string();
            sink.on_result(&call_id, &call.name, false, &msg, Some(&msg));
            sink.on_metric(&call_id, &call.name, false, elapsed_ms(), Some(error_code));
            ToolExecution {
                call,
                result: ToolResult { call_id, content: msg, is_error: true },
            }
        }
    }
}

fn tool_error_code(e: &ToolError) -> &'static str {
    match e {
        ToolError::NotFound(_) => "not_found",
        ToolError::InvalidArgs(_) => "invalid_args",
        ToolError::Failed(_) => "failed",
        ToolError::Timeout { .. } => "timeout",
        ToolError::Cancelled => "cancelled",
        ToolError::Internal(_) => "internal",
    }
}

fn validate_tool_output(spec: &ToolSpec, value: &Value) -> Result<(), String> {
    let Some(schema) = spec.output_schema.clone() else { return Ok(()); };
    let validator = JsonSchemaValidator::new(schema)?;
    validator.validate(value).map_err(|errors| errors.join("; "))
}

fn parse_args(arguments: &str) -> Value {
    serde_json::from_str(arguments).unwrap_or_else(|_| Value::Null)
}

fn preview(v: &Value) -> String {
    let s = if v.is_string() {
        v.as_str().unwrap_or("").to_string()
    } else {
        v.to_string()
    };
    if s.chars().count() > 120 {
        let mut t: String = s.chars().take(120).collect();
        t.push('…');
        t
    } else {
        s
    }
}

/// 规范化的结果内容：字符串值原样，其余 JSON 序列化。
fn value_to_content(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        s.to_string()
    } else {
        v.to_string()
    }
}

fn tool_concurrency_safe(tools: &dyn ToolRegistry, name: &str) -> bool {
    tools.get(name).is_some_and(|t| t.spec().concurrency_safe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::r#loop::tool::{HashMapToolRegistry, Tool, ToolSpec};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockTool {
        spec: ToolSpec,
        delay_ms: u64,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for MockTool {
        fn spec(&self) -> &ToolSpec {
            &self.spec
        }

        async fn execute(&self, args: Value, _ctx: &ToolRunContext<'_>) -> Result<Value, ToolError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            Ok(args)
        }
    }

    fn mock_tool(name: &'static str, safe: bool, delay_ms: u64) -> (Arc<MockTool>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut spec = ToolSpec::new(name, "mock", serde_json::json!({"type": "object"}));
        spec.concurrency_safe = safe;
        (
            Arc::new(MockTool { spec, delay_ms, calls: calls.clone() }),
            calls,
        )
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall { id: id.into(), name: name.into(), arguments: "{\"path\":\"a\"}".into() }
    }

    fn ctx() -> HookCtx {
        HookCtx::new(1, 1, "m", "r", 10)
    }

    #[tokio::test]
    async fn exclusive_tools_serial_and_ordered() {
        let (t1, c1) = mock_tool("read_a", true, 0);
        let (t2, c2) = mock_tool("read_b", true, 0);
        let mut reg = HashMapToolRegistry::new();
        reg.register(t1);
        reg.register(t2);
        let calls = vec![call("c1", "read_a"), call("c2", "read_b")];
        let hook_ctx = ctx();
        let sink: Arc<dyn ToolEventSink> = Arc::new(super::super::tool::NullSink);
        let out = execute_tool_calls(
            Arc::new(reg), calls, &[], &hook_ctx, "r", CancellationToken::new(), sink, 4,
        )
        .await;
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].call.id, "c1");
        assert_eq!(out[1].call.id, "c2");
        assert!(!out[0].result.is_error);
        assert_eq!(c1.load(Ordering::SeqCst), 1);
        assert_eq!(c2.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unknown_tool_returns_error_result() {
        let reg = HashMapToolRegistry::new();
        let hook_ctx = ctx();
        let out = execute_tool_calls(
            Arc::new(reg),
            vec![call("c1", "nope")],
            &[],
            &hook_ctx,
            "r",
            CancellationToken::new(),
            Arc::new(super::super::tool::NullSink),
            4,
        )
        .await;
        assert!(out[0].result.is_error);
        assert!(out[0].result.content.contains("不存在"));
    }

    #[tokio::test]
    async fn hook_skip_short_circuits() {
        struct DenyHook;
        #[async_trait]
        impl LoopHook for DenyHook {
            async fn on_tool_call(
                &self,
                _ctx: &HookCtx,
                _call_id: &str,
                name: &str,
                _args: &Value,
            ) -> ToolDecision {
                if name == "secret" {
                    ToolDecision::Skip("该工具不可用".into())
                } else {
                    ToolDecision::Run
                }
            }
        }
        let (t1, calls) = mock_tool("secret", false, 0);
        let mut reg = HashMapToolRegistry::new();
        reg.register(t1);
        let hook_ctx = ctx();
        let out = execute_tool_calls(
            Arc::new(reg),
            vec![call("c1", "secret")],
            &[Arc::new(DenyHook)],
            &hook_ctx,
            "r",
            CancellationToken::new(),
            Arc::new(super::super::tool::NullSink),
            4,
        )
        .await;
        assert!(out[0].result.is_error);
        assert!(out[0].result.content.contains("被拦截"));
        assert_eq!(calls.load(Ordering::SeqCst), 0); // 未执行
    }

    /// 滚动池回归：3 个并发安全调用、并发上限 2。第一个慢调用占用一个名额时，
    /// 第二个完成后第三个必须立刻补位；如果仍按 chunks 分窗，第三个要等第一个结束才启动。
    #[tokio::test]
    async fn safe_calls_fill_freed_slots_without_waiting_for_slow_peer() {
        struct TimedTool {
            spec: ToolSpec,
            starts: Arc<std::sync::Mutex<Vec<(String, std::time::Instant)>>>,
        }

        #[async_trait]
        impl Tool for TimedTool {
            fn spec(&self) -> &ToolSpec {
                &self.spec
            }

            async fn execute(
                &self,
                args: Value,
                _ctx: &ToolRunContext<'_>,
            ) -> Result<Value, ToolError> {
                let tag = args
                    .get("tag")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
                    .to_string();
                self.starts
                    .lock()
                    .unwrap()
                    .push((tag, std::time::Instant::now()));
                let ms = args.get("ms").and_then(|v| v.as_u64()).unwrap_or(0);
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                Ok(args)
            }
        }

        let starts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut spec = ToolSpec::new("slow_read", "mock", serde_json::json!({"type": "object"}));
        spec.concurrency_safe = true;
        let mut reg = HashMapToolRegistry::new();
        reg.register(Arc::new(TimedTool {
            spec,
            starts: starts.clone(),
        }));
        let call_with_ms = |id: &str, tag: &str, ms: u64| ToolCall {
            id: id.into(),
            name: "slow_read".into(),
            arguments: format!("{{\"ms\":{ms},\"tag\":\"{tag}\"}}"),
        };
        let calls = vec![
            call_with_ms("c1", "first", 120),
            call_with_ms("c2", "second", 10),
            call_with_ms("c3", "third", 0),
        ];
        let hook_ctx = ctx();
        let sink: Arc<dyn ToolEventSink> = Arc::new(super::super::tool::NullSink);
        let out = execute_tool_calls(
            Arc::new(reg),
            calls,
            &[],
            &hook_ctx,
            "r",
            CancellationToken::new(),
            sink,
            2,
        )
        .await;
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].call.id, "c1", "结果必须按模型序提交");
        assert_eq!(out[1].call.id, "c2");
        assert_eq!(out[2].call.id, "c3");
        let times = starts.lock().unwrap().clone();
        assert_eq!(times.len(), 3);
        let at = |tag: &str| {
            times
                .iter()
                .find(|(t, _)| t == tag)
                .map(|(_, instant)| *instant)
                .unwrap_or_else(|| panic!("缺少 {tag} 的启动记录"))
        };
        let third_delay = at("third").duration_since(at("first"));
        assert!(
            third_delay < std::time::Duration::from_millis(80),
            "第三个调用应在 c2 完成后立刻补位，而不是等待 c1（实际延迟 {:?}）",
            third_delay
        );
    }

    #[tokio::test]
    async fn dropping_scheduler_cancels_child_tokens_of_in_flight_tools() {
        use std::sync::atomic::AtomicBool;

        struct ProbeTool {
            spec: ToolSpec,
            started: Arc<AtomicBool>,
            cancelled: Arc<AtomicBool>,
        }

        #[async_trait]
        impl Tool for ProbeTool {
            fn spec(&self) -> &ToolSpec {
                &self.spec
            }

            async fn execute(
                &self,
                _args: Value,
                ctx: &ToolRunContext<'_>,
            ) -> Result<Value, ToolError> {
                let token = ctx.cancel.clone();
                let started = self.started.clone();
                let cancelled = self.cancelled.clone();
                tokio::spawn(async move {
                    started.store(true, Ordering::SeqCst);
                    token.cancelled().await;
                    cancelled.store(true, Ordering::SeqCst);
                });
                std::future::pending::<Result<Value, ToolError>>().await
            }
        }

        let started = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut spec = ToolSpec::new("probe", "mock", serde_json::json!({"type": "object"}));
        spec.concurrency_safe = true;
        let mut reg = HashMapToolRegistry::new();
        reg.register(Arc::new(ProbeTool {
            spec,
            started: started.clone(),
            cancelled: cancelled.clone(),
        }));
        let hook_ctx = ctx();
        let sink: Arc<dyn ToolEventSink> = Arc::new(super::super::tool::NullSink);
        let reg = Arc::new(reg);
        let calls = vec![call("c1", "probe")];
        let handle = tokio::spawn(async move {
            execute_tool_calls(
                reg,
                calls,
                &[],
                &hook_ctx,
                "r",
                CancellationToken::new(),
                sink,
                1,
            )
            .await
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !started.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("工具应已启动");
        handle.abort();
        let _ = handle.await;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while !cancelled.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("调度 future 被 drop 后子令牌必须被取消，阻塞任务才能退出");
    }
}
