"""
Structural Resolver chain for SubAgent lookup.

Per AGENTS.md Agent-First architectural rule, subjective task routing belongs
to agent tool-calls rather than keyword or word-overlap heuristics.  This
module provides only deterministic structural lookup (exact SubAgent name or ID)
plus a pluggable ResolverChain for explicit structured extensions.
"""

from __future__ import annotations

import logging
from abc import ABC, abstractmethod
from dataclasses import dataclass
from typing import TYPE_CHECKING, override

if TYPE_CHECKING:
    from src.domain.model.agent.subagent import SubAgent

logger = logging.getLogger(__name__)


@dataclass
class ResolverResult:
    """Output of a single resolver attempt."""

    subagent: SubAgent | None
    confidence: float
    match_reason: str


class Resolver(ABC):
    """Protocol for a single resolution strategy."""

    @property
    @abstractmethod
    def name(self) -> str:
        """Human-readable resolver name (used in logging / match_reason)."""

    @abstractmethod
    def resolve(
        self,
        query: str,
        threshold: float,
    ) -> ResolverResult:
        """Attempt to resolve *query* to a SubAgent."""


class ExactNameResolver(Resolver):
    """Deterministic structural lookup by exact SubAgent name or ID.

    Replaces legacy bag-of-words keyword and description heuristics so routing
    never guesses semantic intent from free text.
    """

    def __init__(self, subagents: dict[str, SubAgent]) -> None:
        self._by_name = {k.strip().lower(): v for k, v in subagents.items()}
        self._by_id = {v.id.strip().lower(): v for v in subagents.values() if v.id}

    @property
    @override
    def name(self) -> str:
        return "exact_name"

    @override
    def resolve(self, query: str, threshold: float) -> ResolverResult:
        del threshold
        key = query.strip().lower()
        if not key:
            return ResolverResult(subagent=None, confidence=0.0, match_reason="empty identifier")
        subagent = self._by_name.get(key) or self._by_id.get(key)
        if subagent is None:
            return ResolverResult(subagent=None, confidence=0.0, match_reason="no exact match")
        return ResolverResult(
            subagent=subagent,
            confidence=1.0,
            match_reason=f"Exact structural match: {subagent.name}",
        )


class ResolverChain:
    """Ordered chain of :class:`Resolver` instances."""

    def __init__(self, resolvers: list[Resolver]) -> None:
        if not resolvers:
            raise ValueError("ResolverChain requires at least one resolver")
        self._resolvers = list(resolvers)

    @property
    def resolvers(self) -> list[Resolver]:
        """Immutable view of the resolver list."""
        return list(self._resolvers)

    def resolve(self, query: str, threshold: float) -> ResolverResult:
        """Run resolvers in order; return first match above *threshold*."""
        for resolver in self._resolvers:
            result = resolver.resolve(query, threshold)
            if result.subagent is not None:
                logger.debug(
                    "ResolverChain: '%s' matched subagent '%s' (confidence=%.2f)",
                    resolver.name,
                    result.subagent.name,
                    result.confidence,
                )
                return result
        return ResolverResult(
            subagent=None,
            confidence=0.0,
            match_reason="No structural match found",
        )

    def append(self, resolver: Resolver) -> None:
        """Append a resolver to the end of the chain."""
        self._resolvers.append(resolver)

    def prepend(self, resolver: Resolver) -> None:
        """Prepend a resolver to the start of the chain."""
        self._resolvers.insert(0, resolver)
