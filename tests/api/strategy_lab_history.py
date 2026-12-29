"""Force two complete rounds onto distinct SDK pages using only synthetic inputs."""
from pathlib import Path
import os
import sys

from fertile_finance.runtime.unified import Workspace
from unified_fixture import _sample, catalog, config, extended


def seed(root, *, derived_only):
    if derived_only:
        os.umask(0o077)
        root.mkdir(mode=0o700)
        catalog(root)
        ws = Workspace(root)
        ws.bind(_sample(ws, "asset", 1712, display_allowed=False), strategies=["anchor"])
        study = ws.study("dense-research", title="净值复盘", question="能否复核净值")
    else:
        extended(root)
        ws = Workspace(root)
        study = ws.study("dense-research")
    run = study.register(
        ws.active_query(),
        hypothesis="费用后是否仍有差异",
        method="多比例合成对照",
        change="按比例比较",
        expected="检查覆盖与回撤",
        trials=[
            ws.trial(
                "anchor", label=f"anchor-{n}",
                config=config(weights=["1"], percent=f"0.{n:02}"),
            )
            for n in range(5, 60, 5)
        ],
    )
    run.run()
    run.review(
        verdict="inconclusive", finding="合成输入仅供流程核对", counterexample="样本不足",
        next_step="复核来源", framework="已核对计算", data="已核对合成时钟",
    )


if __name__ == "__main__":
    seed(Path(sys.argv[1]), derived_only=sys.argv[2:] == ["--derived-only"])
