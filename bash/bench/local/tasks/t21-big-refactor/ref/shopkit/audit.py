"""Audit trail of every operation that changes stock or an order."""

from dataclasses import dataclass, field


@dataclass(frozen=True)
class AuditEntry:
    seq: int
    action: str
    target: str
    details: dict = field(default_factory=dict)


class AuditLog:
    """Append-only, in-memory audit log. Sequence numbers start at 1."""

    def __init__(self):
        self.entries = []

    def record(self, action, target, **details):
        entry = AuditEntry(len(self.entries) + 1, action, target, dict(details))
        self.entries.append(entry)
        return entry

    def actions(self):
        return [e.action for e in self.entries]

    def for_target(self, target):
        return [e for e in self.entries if e.target == target]

    def __len__(self):
        return len(self.entries)
