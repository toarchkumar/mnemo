"""Zero-bloat official agent framework integrations for `mnemo_engine`.

Submodules (lazy imports only — zero mandatory framework runtime dependencies):
- `mnemo_engine.integrations.hermes`: `MnemoMemoryProvider` & `register(ctx)`
  drop-in Hermes Agent `MemoryProvider` plugin.
- `mnemo_engine.integrations.langgraph`: `MnemoStore` (sync + async LangGraph
  `BaseStore` with strict namespace segment-boundary isolation).
- `mnemo_engine.integrations.tools`: `mnemo_tools(db)` typed callables for
  PydanticAI, OpenAI Agents Python SDK, and CrewAI, plus `MnemoCache`.
"""

from __future__ import annotations

from .hermes import MnemoMemoryProvider
from .langgraph import MnemoStore
from .tools import MnemoCache, mnemo_tools

__all__ = ["MnemoMemoryProvider", "MnemoStore", "MnemoCache", "mnemo_tools"]
