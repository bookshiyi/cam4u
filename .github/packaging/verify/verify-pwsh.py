#!/usr/bin/env python3
"""对 PowerShell 代码做语法检查，只用 parser，不执行。

覆盖两种形态：
  - workflow 里内联的 `shell: pwsh` 步骤（含 workflow/job 级 defaults 继承）
  - `.github/**/*.ps1` 独立脚本

这是唯一没有静态检查的脚本形态：写错一个花括号要等到发布时才在 Windows
runner 上炸。交给 PowerShell 自己的 parser 检查成本很低。

注意：这只是"语法门槛"，不等于"已可执行"——参数绑定、外部命令是否存在、
`$LASTEXITCODE` 语义都不在检查范围内。

用法：verify-pwsh.py
环境变量：PWSH 可覆盖可执行文件路径。
退出码：0 通过，1 有语法错误，2 跳过（没有 pwsh 或没有 PyYAML）。
"""

from __future__ import annotations

import glob
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]

try:
    import yaml
except ImportError:
    print("  skipped: PyYAML not installed, PowerShell not checked", file=sys.stderr)
    sys.exit(2)

# 路径和标签通过环境变量传入：直接拼进 -Command 时，任何含撇号的 step 名字
# 都会让检查器自己语法错误，从而误报"脚本解析失败"。
PARSE = (
    "$errors = $null; "
    "[void][System.Management.Automation.Language.Parser]::ParseFile("
    "$env:PS_SCRIPT, [ref]$null, [ref]$errors); "
    "if ($errors.Count -gt 0) { "
    "$errors | ForEach-Object { "
    "Write-Host ($env:PS_LABEL + ':' + $_.Extent.StartLineNumber + ': ' + $_.Message) }; "
    "exit 1 }"
)

# GitHub 表达式（${{ ... }}）在真实运行前会被替换；解析前先抹掉，
# 否则含引号或方括号的表达式会被当成 PowerShell 语法错误。
EXPRESSION = re.compile(r"\$\{\{.*?\}\}", re.S)


def effective_shell(step, job_defaults, workflow_defaults):
    return str(step.get("shell") or job_defaults or workflow_defaults or "")


def inline_scripts(workdir: Path):
    """从 workflow 里抽出所有实际以 pwsh 运行的 run 块。"""
    workflows = sorted(
        glob.glob(str(ROOT / ".github" / "workflows" / "*.yml"))
        + glob.glob(str(ROOT / ".github" / "workflows" / "*.yaml"))
    )

    counter = 0
    for workflow in workflows:
        doc = yaml.safe_load(Path(workflow).read_text(encoding="utf-8")) or {}
        if not isinstance(doc, dict):
            continue
        workflow_defaults = (doc.get("defaults") or {}).get("run", {}).get("shell")

        for job_name, job in (doc.get("jobs") or {}).items():
            if not isinstance(job, dict):
                continue
            job_defaults = (job.get("defaults") or {}).get("run", {}).get("shell")

            for index, step in enumerate(job.get("steps") or []):
                if not isinstance(step, dict) or "run" not in step:
                    continue
                shell = effective_shell(step, job_defaults, workflow_defaults)
                if not shell.startswith("pwsh"):
                    continue

                label = f"{Path(workflow).name}:{job_name}[{index}] {step.get('name', '')}"
                script = workdir / f"inline{counter}.ps1"
                counter += 1
                script.write_text(
                    EXPRESSION.sub("__github_expression__", str(step["run"])),
                    encoding="utf-8",
                )
                yield label, script


def repository_scripts():
    """仓库里的独立 .ps1 脚本。"""
    pattern = str(ROOT / ".github" / "**" / "*.ps1")
    for path in sorted(glob.glob(pattern, recursive=True)):
        yield str(Path(path).relative_to(ROOT)), Path(path)


def main() -> None:
    pwsh = os.environ.get("PWSH") or shutil.which("pwsh")
    if not pwsh:
        # 退出码 2 = 跳过（本地没装 pwsh）；CI 的 ubuntu runner 自带 pwsh。
        print("  skipped: pwsh not installed, PowerShell not checked", file=sys.stderr)
        sys.exit(2)

    checked = 0
    failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        for label, script in list(inline_scripts(Path(tmp))) + list(repository_scripts()):
            checked += 1
            try:
                result = subprocess.run(
                    [pwsh, "-NoProfile", "-NonInteractive", "-Command", PARSE],
                    capture_output=True,
                    text=True,
                    timeout=120,
                    encoding="utf-8",
                    errors="replace",
                    env={**os.environ, "PS_SCRIPT": str(script), "PS_LABEL": label},
                )
            except OSError as exc:
                sys.exit(f"::error::cannot run pwsh at '{pwsh}': {exc}")
            if result.returncode != 0:
                failures += 1
                sys.stderr.write(result.stdout)
                sys.stderr.write(result.stderr)

    if failures:
        sys.exit(f"{failures} PowerShell script(s) failed to parse")

    print(f"checked PowerShell: {checked} script(s)", file=sys.stderr)


if __name__ == "__main__":
    main()
