#!/usr/bin/env python3
"""检测 YAML 里的重复 key。

`yaml.safe_load` 和 Ruby 的 `YAML.load_file` 对重复 key 都是"后者覆盖前者"，
而 GitHub Actions 加载 workflow 时直接拒绝——所以一个重复的 job id 会让整条
流水线起不来，而所有本地检查却是绿的。必须显式挡住。

重复的映射键在真实文件里几乎总是复制粘贴事故；YAML 的合并键（`<<`）在这里
不需要，所以不做特殊处理。

用法：verify-yaml.py [file ...]（缺省检查 .github 下所有 workflow/action）
退出码：0 通过，1 有重复 key，2 缺少解析器（跳过）。
"""

from __future__ import annotations

import glob
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]

try:
    import yaml
except ImportError:  # 和 verify-inputs.sh 的 yaml_parser 探测保持一致：跳过而不是失败
    print("  skipped: PyYAML not installed, duplicate keys not checked", file=sys.stderr)
    sys.exit(2)


class UniqueKeyLoader(yaml.SafeLoader):
    pass


def construct_mapping(loader, node, deep=False):
    loader.flatten_mapping(node)
    mapping = {}
    seen = set()
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node, deep=deep)
        # Actions 的 job key / input 名是大小写不敏感的，YAML 层却是两个不同的 key。
        identity = str(key).lower()
        if identity in seen:
            raise yaml.constructor.ConstructorError(
                None,
                None,
                f"duplicate key {key!r}",
                key_node.start_mark,
            )
        seen.add(identity)
        mapping[key] = loader.construct_object(value_node, deep=deep)
    return mapping


UniqueKeyLoader.add_constructor(
    yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, construct_mapping
)


def display(path: str) -> str:
    """仓库内文件用相对路径；外部路径（手动调用 verify-yaml.py 时）原样显示。"""
    try:
        return str(Path(path).relative_to(ROOT))
    except ValueError:
        return path


def main() -> None:
    paths = sys.argv[1:] or sorted(
        glob.glob(str(ROOT / ".github" / "workflows" / "*.yml"))
        + glob.glob(str(ROOT / ".github" / "workflows" / "*.yaml"))
        + glob.glob(str(ROOT / ".github" / "actions" / "*" / "action.yml"))
        + glob.glob(str(ROOT / ".github" / "actions" / "*" / "action.yaml"))
    )

    failures = 0
    for path in paths:
        try:
            with open(path, encoding="utf-8") as handle:
                yaml.load(handle, Loader=UniqueKeyLoader)
        except yaml.constructor.ConstructorError as error:
            failures += 1
            line = error.problem_mark.line + 1 if error.problem_mark else "?"
            print(f"::error::{display(path)}:{line}: {error.problem}", file=sys.stderr)
        except yaml.YAMLError as error:
            failures += 1
            print(f"::error::{display(path)}: {error}", file=sys.stderr)

    if failures:
        sys.exit(f"{failures} file(s) with duplicate or invalid YAML keys")

    print(f"  checked for duplicate keys: {len(paths)} files", file=sys.stderr)


if __name__ == "__main__":
    main()
