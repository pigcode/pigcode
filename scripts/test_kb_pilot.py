"""核对试用材料、计时和评分的公开命令。"""
from pathlib import Path
import json
import subprocess
import sys
import tempfile
import unittest


class PilotTest(unittest.TestCase):
    def command(self, *args):
        return subprocess.run(
            [sys.executable, str(Path(__file__).with_name("kb_pilot.py")), *args],
            capture_output=True, text=True, check=False,
        )

    def test_prepare_keeps_answers_out_of_the_timer_and_never_overwrites(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "核对练习"
            result = self.command("prepare", root)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(len(list((root / "项目" / "docs").glob("*.md"))), 10)
            timer = (root / "试点计时.html").read_text()
            self.assertIn("为什么又多出一篇", timer)
            self.assertNotIn("kb_same_name_link", timer)
            self.assertNotIn("https://", timer)
            self.assertIn("kb_same_name_link", (root / "评分参考.md").read_text())
            original = root / "项目" / "docs" / "同名双链.md"
            original.write_text("自有内容")
            self.assertNotEqual(self.command("prepare", root).returncode, 0)
            self.assertEqual(original.read_text(), "自有内容")

    def test_board_matches_the_two_device_workload_and_keeps_local_edits(self):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp) / "大库项目"
            result = self.command("board", project)
            self.assertEqual(result.returncode, 0, result.stderr)
            docs = project / "docs"
            view = docs / ".pigcode-kb" / "views" / "release-board.json"
            self.assertEqual(json.loads(view.read_text(encoding="utf-8"))["groupBy"], "status")
            self.assertTrue((docs / ".pigcode-kb" / "types" / "task.json").is_file())
            notes = sorted((docs / "任务").glob("*.md"))
            self.assertEqual(len(notes), 10000)
            self.assertEqual(notes[-1].name, "发布-09999.md")
            self.assertIn("owner: 末页伙伴", notes[-1].read_text(encoding="utf-8"))
            self.assertIn("priority: 9999", notes[-1].read_text(encoding="utf-8"))
            self.assertIn("owner: 发布组", notes[0].read_text(encoding="utf-8"))
            entry = docs / "旅途记录.md"
            entry.write_text("手机上补记", encoding="utf-8")
            self.assertEqual(self.command("board", project).returncode, 2)
            self.assertEqual(entry.read_text(encoding="utf-8"), "手机上补记")

    def test_score_requires_10_distinct_cases_and_all_four_checks_within_120_seconds(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "记录.json"
            data = [{"id": i, "elapsedMs": 120000, "checks": [True] * 4} for i in range(1, 11)]
            data[2]["elapsedMs"] += 1
            data[6]["checks"][2] = False
            path.write_text(json.dumps(data))
            score = self.command("score", path)
            self.assertEqual(score.returncode, 0, score.stderr)
            self.assertIn("8/10", score.stdout)
            data[3]["checks"][0] = False
            path.write_text(json.dumps(data))
            failed = self.command("score", path)
            self.assertEqual(failed.returncode, 1)
            self.assertIn("7/10", failed.stdout)
            data[4]["id"] = 1
            path.write_text(json.dumps(data))
            self.assertEqual(self.command("score", path).returncode, 2)


if __name__ == "__main__":
    unittest.main()
