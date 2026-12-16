"""Hermes Agent host-isolation plugin shim for emnemo (`mnemo-engine`).

Copy this file to `$HERMES_HOME/plugins/emnemo/__init__.py` when running Hermes
Agent with `plugins.isolation: host`. In default `in_process` mode, installing
`pip install mnemo-engine` automatically registers the `emnemo` memory provider
via the `hermes_agent.memory_providers` entry point.
"""

from mnemo_engine.integrations.hermes import MnemoMemoryProvider, register

__all__ = ["MnemoMemoryProvider", "register"]
