# 混合检索参数扫描（OFAT：一次只动一个参数，其余保持默认）
#
# 用法（PowerShell，任意目录）：
#   .\sweep_hybrid.ps1 -Cases "base","a0.4:fusion_alpha=0.4","rrf30:rrf_k=30"
#   .\sweep_hybrid.ps1 -Cases "base" -QuerySet queries_robust.jsonl -ExpectedSet expected_robust.jsonl
#
# 前置：
#   1) 已构建 release 基准：cargo build --release --bin benchmark --features bench
#   2) 目标 KB 已有索引（参数扫描是纯查询端改动，**不需要** --reindex）
#
# 每个 case 输出 <OutDir>\<name>.json（benchmark --json），
# 全部跑完后汇总 <OutDir>\sweep_summary.csv（一行一 case）。

param(
    [Parameter(Mandatory = $true)][string[]]$Cases,
    [string]$Kb = "G:\gitProject\mdgo",
    [string]$QuerySet = "queries.jsonl",
    [string]$ExpectedSet = "expected.jsonl",
    [string]$Mode = "hybrid",
    [int]$Topk = 20,
    [string]$OutDir = "G:\gitProject\mdgo\retrieval_eval\sweep_results",
    [string]$BenchExe = "G:\gitProject\mdgo\tauri\src-tauri\target\release\benchmark.exe",
    [string]$EvalDir = "G:\gitProject\mdgo\retrieval_eval"
)

$ErrorActionPreference = "Stop"
if (-not (Test-Path $BenchExe)) {
    Write-Error "未找到 $BenchExe —— 先执行: cargo build --release --bin benchmark --features bench"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$results = @()
foreach ($case in $Cases) {
    # case 格式: "name" 或 "name:key=value,key=value"
    $parts = $case.Split(":", 2)
    $name = $parts[0]
    $overrides = @()
    if ($parts.Length -gt 1 -and $parts[1]) {
        foreach ($kv in $parts[1].Split(",")) {
            if ($kv) { $overrides += @("--set", $kv) }
        }
    }
    $jsonPath = Join-Path $OutDir "$name.json"
    Write-Host "===== [$name] $($parts[1]) =====" -ForegroundColor Cyan

    $argv = @("--kb", $Kb,
              "--queries", (Join-Path $EvalDir $QuerySet),
              "--expected", (Join-Path $EvalDir $ExpectedSet),
              "--topk", "$Topk",
              "--mode", $Mode,
              "--json", $jsonPath) + $overrides

    $stdout = & $BenchExe @argv 2>&1
    $exit = $LASTEXITCODE
    $stdout | ForEach-Object { "$_" } | Tee-Object -FilePath (Join-Path $OutDir "$name.log")
    if ($exit -ne 0) {
        Write-Warning "[$name] 失败 (exit=$exit)"
        continue
    }
    if (Test-Path $jsonPath) {
        $j = Get-Content $jsonPath -Raw | ConvertFrom-Json
        $results += [pscustomobject]@{
            case            = $name
            overrides       = $parts[1]
            recall_at_5     = $j.metrics.recall_at_5
            recall_at_10    = $j.metrics.recall_at_10
            recall_at_topk  = $j.metrics.recall_at_topk
            mrr             = $j.metrics.mrr
            ndcg_at_5       = $j.metrics.ndcg_at_5
            ndcg_at_10      = $j.metrics.ndcg_at_10
            zero_hit_rate   = $j.metrics.zero_hit_rate
            latency_avg_ms  = $j.metrics.latency_avg_ms
            latency_p95_ms  = $j.metrics.latency_p95_ms
        }
    }
}

if ($results.Count -gt 0) {
    $csv = Join-Path $OutDir "sweep_summary.csv"
    $results | Export-Csv -Path $csv -NoTypeInformation -Encoding UTF8
    Write-Host "`n汇总: $csv" -ForegroundColor Green
    $results | Format-Table case, recall_at_10, mrr, ndcg_at_10, zero_hit_rate, latency_avg_ms
}
