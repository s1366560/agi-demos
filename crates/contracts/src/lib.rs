//! `agistack-contracts`: Decoupled domain HTTP and WebSocket DTOs with 1:1
//! `ts-rs` TypeScript bindings exported to `apps/web/src/generated/`.
//!
//! By default this crate has ZERO dependency on `agistack-core`, enabling
//! `agistack-api` to stay a pure 5-responsibility Host shell. Enable the
//! opt-in `core-conversions` feature in `apps/host` and integration tests for
//! `From<&agistack_core::...>` conversions.

#[cfg(feature = "core-conversions")]
pub mod core_conversions;
#[cfg(feature = "core-conversions")]
mod core_event_conversions;
pub mod domain_plugins;
pub mod llm;
pub mod recovery;
pub mod session;
pub mod session_events;
pub mod wire;
pub mod workspace;

#[cfg(feature = "core-conversions")]
pub use core_conversions::format_turn_end_reason;
pub use domain_plugins::{
    AddMcpServerRequest, ApprovePlanRequest, AuditEntryDto, CapabilitiesStatusDto,
    ConnectExecdRequest, CreateMemoryRequest, DeliverableDto, DistillSessionResponse,
    ExecutionModeDto, GraphEdgeDto, GraphNodeDto, GraphSliceDto, McpServerSummaryDto,
    MemoryItemDto, PlanDocumentDto, ProjectRuleDto, RegisterWorkflowRequest, RunWorkflowRequest,
    ScheduleDto, SettingsNamespaceDto, SkillSummaryDto, TelemetrySummaryDto, TodoItemDto,
    ToggleSkillRequest, WorkflowRunDto, WorkflowStepOutcome, WorkflowSummaryDto,
};
pub use llm::{
    ConfigureLlmProviderRequest, ConfigureLlmProviderResponse, LlmRouterStatusDto,
    ModelsDevCanonicalModelDto, ModelsDevCatalogResponseDto, ModelsDevCatalogStatusDto,
    ModelsDevModelDto, ModelsDevModelProviderOfferingDto, ModelsDevProviderDetailDto,
    ModelsDevProviderSummaryDto, TestLlmRequest, TestLlmResponse,
};
pub use session::{
    AttachmentMetaDto, CreateSessionRequest, CreateSessionResponse, ForkSessionRequest,
    PendingApprovalDto, PermissionPresetDto, PresetSummaryDto, RenameSessionRequest,
    ResolveApprovalRequest, SendMessageRequest, SendMessageResponse, SessionLineageDto,
    SessionSearchHitDto, SessionSnapshotDto, SessionSummaryDto, SteerRequest, TeamTaskDto,
    TokenUsageDto, ToolCardDto, ToolCardViewDto, UpdateSessionMetaRequest, UploadAttachmentRequest,
};
pub use session_events::{
    CompactStreamFrameDto, ContentBlockDto, EpochHeaderDto, MessageSourceDto, QueuedInputDto,
    SessionEventDto, SessionEventPayloadDto, SubagentCatalogEntryDto, ToolCallSpecDto,
    ToolErrorInfoDto,
};
pub use wire::{
    ClientWireCommand, ServerWireFrame, StreamFrameDto, TerminalClientFrame, TerminalServerFrame,
};
pub use workspace::{
    AddWorkspaceFolderRequest, CreateDirectoryRequest, CreateTerminalRequest,
    CreateWorktreeRequest, DirectoryEntryDto, DirectoryListResponse, FileContentResponse,
    RevertFileRequest, SwitchWorkspaceRequest, SwitchWorkspaceResponse, TerminalSessionDto,
    UpdateWorkspaceFoldersRequest, WorkspaceChangeDto, WorkspaceFileEntryDto, WorkspaceFolderDto,
    WorkspaceInfoDto, WorkspaceMetadataDto, WorkspaceProfileDto, WorkspaceReloadResponse,
    WorktreeDto,
};
