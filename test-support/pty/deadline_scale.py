"""One shared load-scaled wall-clock deadline for the battery selftests (BTL1-01, BTL1-02, BTL1-05).

The scale is max(1, load1 / ncpu): an idle machine keeps today's deadlines, a loaded one gets proportionally more time.
Both readings are injectable; a selftest passes SELFTEST_LOAD1 and SELFTEST_NCPU so its result never depends on real load.
"""

from __future__ import annotations

import math
import os

# Fixed reading for the selftests: load1 8.0 on 4 cpus, scale exactly 2.
SELFTEST_LOAD1 = 8.0
SELFTEST_NCPU = 4
# A scale never exceeds this, so a bad reading cannot turn a deadline into never-expires.
MAX_SCALE = 10.0


def load_scale(load1: float | None = None, ncpu: int | None = None) -> float:
    """max(1, load1 / ncpu); defaults are os.getloadavg()[0] and os.cpu_count()."""
    if load1 is None:
        try:
            load1 = os.getloadavg()[0]
        except OSError:  # no load average on this platform: behave as idle
            load1 = 0.0
    if ncpu is None:
        ncpu = os.cpu_count()
    if not math.isfinite(load1) or load1 < 0:
        raise ValueError(f"load1 must be a finite, non-negative number, got {load1!r}")
    return min(MAX_SCALE, max(1, load1 / max(1, ncpu or 1)))


def scaled_deadline(seconds: float, load1: float | None = None, ncpu: int | None = None) -> float:
    """A wall-clock deadline in seconds multiplied by load_scale()."""
    if not math.isfinite(seconds) or seconds < 0:
        raise ValueError(f"seconds must be a finite, non-negative number, got {seconds!r}")
    return seconds * load_scale(load1, ncpu)
