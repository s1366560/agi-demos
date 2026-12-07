"""Negotiating entrypoint for hosts that support correlated guest calls."""

from plugins.business.environments.guest.dispatch import OPERATIONS
from plugins.business.guest_runtime.serve import main

if __name__ == "__main__":
    main(OPERATIONS, negotiate=True)
