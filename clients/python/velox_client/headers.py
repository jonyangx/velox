"""可编程 header 注入点（FR-8/AC-8）：所有出站请求统一经过注入点；默认不注入任何头。

语义规格 §7.1；注入上下文含 target（Registry/Config/Mesh）与操作标识。
"""
from __future__ import annotations

import enum
from dataclasses import dataclass
from typing import Callable


class InjectTarget(enum.Enum):
    """出站请求目标分类（覆盖三类调用面）。"""

    REGISTRY = "registry"
    CONFIG = "config"
    MESH = "mesh"


@dataclass(frozen=True)
class InjectContext:
    """注入上下文：target + 操作标识（如 register / heartbeat / get_config）。"""

    target: InjectTarget
    operation: str


HeaderInjector = Callable[[InjectContext, dict[str, str]], None]
"""header 注入器（Callable 形态，惯用）：作用于全部出站请求；默认不注入任何头（AC-8③）。"""
