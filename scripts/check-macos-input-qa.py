#!/usr/bin/env python3
"""会抢占桌面的 macOS 自测入口，在启动 App 或发送输入前调用本检查。"""
import os
import subprocess
import sys


def main():
    if sys.platform != "darwin":
        return 2
    model = subprocess.check_output(["/usr/sbin/sysctl", "-n", "hw.model"], text=True).strip()
    if not model.startswith("VirtualMac") or os.environ.get("PIGCODE_QA_DEDICATED_GUEST") != "1":
        print("已阻止共享 Mac 桌面上的前台输入自测。请在专用 macOS 测试虚机内运行；"
              "由该虚机的启动器声明 PIGCODE_QA_DEDICATED_GUEST=1。", file=sys.stderr)
        return 2
    if len(sys.argv) == 1:
        return 0
    if sys.argv[1] == "--" and len(sys.argv) > 2:
        return subprocess.call(sys.argv[2:])
    print("用法：check-macos-input-qa.py [-- 测试命令及参数]", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
