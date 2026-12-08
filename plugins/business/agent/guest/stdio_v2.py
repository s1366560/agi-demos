"""Negotiating entrypoint for hosts that support correlated guest calls."""

import asyncio

from plugins.business.agent.guest.stdio import main

if __name__ == "__main__":
    asyncio.run(main(negotiate=True))
