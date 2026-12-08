"""Negotiating entrypoint for hosts that support correlated guest calls."""

from plugins.business.guest_runtime.serve import main
from plugins.business.knowledge.guest.dispatch import OPERATIONS

if __name__ == "__main__":
    main(OPERATIONS, negotiate=True)
