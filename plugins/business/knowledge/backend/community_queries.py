"""Read-only community list bound to the invoking project's approved scope."""

from typing import TYPE_CHECKING, Any

from pydantic import BaseModel, ConfigDict, Field

if TYPE_CHECKING:
    from src.host.operations.application_commands import PackageOperationContext, Progress


class CommunitiesQuery(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    limit: int = Field(default=50, ge=1, le=200)
    offset: int = Field(default=0, ge=0, le=2147483647)
    min_members: int | None = Field(default=None, ge=1, le=100000)


async def list_communities(
    ctx: "PackageOperationContext", payload: dict[str, Any], progress: "Progress | None"
) -> dict[str, Any]:
    from plugins.business.knowledge.guest.commands import list_communities as shaped
    from src.host.operations.business_guest.loopback import call_in_guest

    return await call_in_guest(ctx, shaped, payload, progress)


COMMUNITY_OPERATIONS = {
    "app.knowledge.communities.list": list_communities,
}
