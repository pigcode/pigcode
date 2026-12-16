#!/usr/bin/env python3
"""生成知识库复测题、万张卡片项目，或核对匿名计时记录。只依赖 Python 标准库。"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys

SAMPLES = Path(__file__).resolve().parents[1] / "fixtures" / "kb_manual"
FINGERPRINT = "8460c307a278fb417a0bef7403cdfa5f4d8ec11542563b7eaa0d876eb7604be3"
CHECKS = ["适用结论", "支持结论的原段", "修复版本", "复测步骤"]


def prepare(folder: Path) -> None:
    raw = (SAMPLES / "pilot.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != FINGERPRINT:
        raise ValueError("题集已变化，请核对版本和评分依据。")
    samples = json.loads(raw)
    questions = [{"id": i, "problem": c["problem"]} for i, c in enumerate(samples, 1)]
    encoded = json.dumps(questions, ensure_ascii=False).replace("<", r"\u003c")
    timer = (SAMPLES / "timer.html").read_text(encoding="utf-8")
    page = timer.replace("__QUESTIONS__", encoded).replace(
        "__CHECKS__", json.dumps(CHECKS, ensure_ascii=False)
    )
    # Create exclusively. Never merge a drill with a previous participant's files.
    folder.mkdir(parents=True, exist_ok=False)
    docs = folder / "项目" / "docs"
    docs.mkdir(parents=True)
    key = [
        "# 评分参考",
        "",
        "供观察者在参与者停止计时后使用。请不要把此文件或计时页挂载到知识库。",
        "",
        "参与者需要在新会话中找到手册。复述含义一致即可，原段必须能打开，版本可用唯一的提交短号。"
        "四项分别核对，120 秒内四项全部符合算成功。不得事前展示答案或帮助参与者选中手册。",
        "",
    ]
    for i, case in enumerate(samples, 1):
        title = case["title"]
        body = (
            f"# {title}\n\n## 处理结论\n\n{case['conclusion']}\n\n"
            f"- 适用版本　修复提交 {case['fix']}\n"
            f"- 依据　{case['path']} · {case['test']}\n"
            f"- 复测步骤　{case['steps']}\n"
        )
        (docs / f"{title}.md").write_text(body, encoding="utf-8")
        key += [f"## 第 {i} 题　{title}", "", case["problem"], "",
                f"- 结论　{case['conclusion']}", f"- 原段　{title}.md → 处理结论",
                f"- 版本　{case['fix']}", f"- 依据　{case['path']} · {case['test']}",
                f"- 复测　{case['steps']}", ""]
    (folder / "试点计时.html").write_text(page, encoding="utf-8")
    (folder / "评分参考.md").write_text("\n".join(key), encoding="utf-8")
    print(f"仅挂载 {docs}，用浏览器打开同级试点目录中的试点计时.html。")


def board(folder: Path) -> None:
    """生成与双端演练一致的万张卡片和一篇可离线修改的笔记。"""
    example = SAMPLES.parents[1] / "examples" / "knowledge-base" / ".pigcode-kb"
    folder.mkdir(parents=True, exist_ok=False)
    docs = folder / "docs"
    tasks = docs / "任务"
    tasks.mkdir(parents=True)
    for name in (
        "manifest.json", "types/task.json", "views/release-board.json",
        "templates/task.md", "templates/daily.md",
    ):
        target = docs / ".pigcode-kb" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((example / name).read_bytes())
    (docs / "旅途记录.md").write_text("出发前的版本。", encoding="utf-8")
    for i in range(10000):
        status = ("todo", "doing", "done")[i % 3]
        owner = "末页伙伴" if i == 9999 else "发布组"
        text = (
            f"---\ntype: task\nstatus: {status}\nowner: {owner}\n"
            f"priority: {i}\n---\n发布事项 {i}"
        )
        (tasks / f"发布-{i:05}.md").write_bytes(text.encode("utf-8"))
    print(f"在桌面端挂载 {docs}，打开「发布看板」，按「末页伙伴」筛选最后一张卡片。")


def score(path: Path) -> bool:
    results = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(results, list) or len(results) != 10:
        raise ValueError("需要完成全部 10 题。")
    seen = set()
    passed = 0
    for item in results:
        if not isinstance(item, dict) or set(item) != {"id", "elapsedMs", "checks"}:
            raise ValueError("请使用本轮计时页直接导出的记录。")
        no, ms, checks = item["id"], item["elapsedMs"], item["checks"]
        if type(no) is not int or no not in range(1, 11) or no in seen:
            raise ValueError("题号应为 1 到 10，且不能重复。")
        if type(ms) is not int or ms < 0 or not isinstance(checks, list) or len(checks) != 4:
            raise ValueError("请核对计时和四项评分。")
        if not all(type(c) is bool for c in checks):
            raise ValueError("评分须为布尔值。")
        seen.add(no)
        missing = [label for ok, label in zip(checks, CHECKS) if not ok]
        if ms > 120000:
            missing.append("超过两分钟")
        if not missing:
            passed += 1
        print(f"第 {no} 题　{ms / 1000:.2f} 秒　{'，'.join(missing) or '通过'}")
    print(f"四项齐全且用时不超过两分钟　{passed}/10")
    return passed >= 8


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("prepare", help="生成试用材料").add_argument("folder", type=Path)
    sub.add_parser("board", help="生成万张卡片测试项目").add_argument("folder", type=Path)
    sub.add_parser("score", help="复核匿名计时记录").add_argument("path", type=Path)
    args = parser.parse_args()
    try:
        if args.action == "prepare":
            prepare(args.folder)
            return 0
        if args.action == "board":
            board(args.folder)
            return 0
        return 0 if score(args.path) else 1
    except FileExistsError:
        print("目标目录已存在，请指定一个新的目录。", file=sys.stderr)
    except (ValueError, OSError) as err:
        print(err, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
