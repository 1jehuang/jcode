//! Pre-generated protobuf types for `proto/distributed.proto`
//!
//! Hand-written to match the tonic/prost-generated types exactly.
//! Used when protoc is not available (no `proto-gen` feature).
//! When protoc is available, `tonic::include_proto!("distributed")` is used instead.

use prost::Message;
use std::collections::HashMap;

// ===== Heartbeat Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct HeartbeatRequest {
    #[prost(string, tag = "1")]
    pub leader_id: String,
    #[prost(uint64, tag = "2")]
    pub term: u64,
    #[prost(int64, tag = "3")]
    pub timestamp: i64,
    #[prost(map = "string, string", tag = "4")]
    pub metadata: HashMap<String, String>,
    #[prost(string, repeated, tag = "5")]
    pub committed_log_entries: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct HeartbeatResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
    #[prost(uint64, tag = "2")]
    pub term: u64,
    #[prost(string, tag = "3")]
    pub follower_id: String,
    #[prost(int64, tag = "4")]
    pub last_heartbeat_received: i64,
}

// ===== Election Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct VoteRequest {
    #[prost(string, tag = "1")]
    pub candidate_id: String,
    #[prost(uint64, tag = "2")]
    pub term: u64,
    #[prost(uint64, tag = "3")]
    pub last_log_index: u64,
    #[prost(uint64, tag = "4")]
    pub last_log_term: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct VoteResponse {
    #[prost(bool, tag = "1")]
    pub vote_granted: bool,
    #[prost(uint64, tag = "2")]
    pub term: u64,
    #[prost(string, tag = "3")]
    pub voter_id: String,
    #[prost(string, tag = "4")]
    pub reason: String,
}

// ===== State Sync Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct StateSyncRequest {
    #[prost(string, tag = "1")]
    pub source_node_id: String,
    #[prost(uint64, tag = "2")]
    pub term: u64,
    #[prost(bytes, tag = "3")]
    pub state_data: Vec<u8>,
    #[prost(string, tag = "4")]
    pub state_type: String,
    #[prost(uint64, tag = "5")]
    pub version: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct StateSyncResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
    #[prost(uint64, tag = "2")]
    pub current_version: u64,
    #[prost(bytes, tag = "3")]
    pub conflict_data: Vec<u8>,
    #[prost(string, tag = "4")]
    pub resolution_strategy: String,
}

// ===== Task Distribution Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct TaskDistributionRequest {
    #[prost(string, tag = "1")]
    pub task_id: String,
    #[prost(string, tag = "2")]
    pub task_type: String,
    #[prost(bytes, tag = "3")]
    pub payload: Vec<u8>,
    #[prost(map = "string, string", tag = "4")]
    pub metadata: HashMap<String, String>,
    #[prost(uint64, tag = "5")]
    pub priority: u64,
    #[prost(int64, tag = "6")]
    pub deadline: i64,
    #[prost(string, repeated, tag = "7")]
    pub required_capabilities: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct TaskDistributionResponse {
    #[prost(bool, tag = "1")]
    pub accepted: bool,
    #[prost(string, tag = "2")]
    pub worker_node_id: String,
    #[prost(string, tag = "3")]
    pub execution_id: String,
    #[prost(int64, tag = "4")]
    pub estimated_completion_time: i64,
}

// ===== Node Registration Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct NodeCapabilities {
    #[prost(string, repeated, tag = "1")]
    pub supported_tasks: Vec<String>,
    #[prost(uint32, tag = "2")]
    pub max_concurrent_tasks: u32,
    #[prost(uint64, tag = "3")]
    pub available_memory_mb: u64,
    #[prost(float, tag = "4")]
    pub cpu_cores: f32,
    #[prost(bool, tag = "5")]
    pub gpu_available: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct NodeMetadata {
    #[prost(string, tag = "1")]
    pub version: String,
    #[prost(string, tag = "2")]
    pub os: String,
    #[prost(string, tag = "3")]
    pub arch: String,
    #[prost(map = "string, string", tag = "4")]
    pub labels: HashMap<String, String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct NodeRegistrationRequest {
    #[prost(string, tag = "1")]
    pub node_id: String,
    #[prost(string, tag = "2")]
    pub host: String,
    #[prost(uint32, tag = "3")]
    pub port: u32,
    #[prost(string, tag = "4")]
    pub role: String,
    #[prost(message, tag = "5")]
    pub capabilities: Option<NodeCapabilities>,
    #[prost(message, tag = "6")]
    pub metadata: Option<NodeMetadata>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PeerInfo {
    #[prost(string, tag = "1")]
    pub node_id: String,
    #[prost(string, tag = "2")]
    pub address: String,
    #[prost(string, tag = "3")]
    pub role: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct NodeRegistrationResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
    #[prost(string, tag = "2")]
    pub assigned_role: String,
    #[prost(uint64, tag = "3")]
    pub current_term: u64,
    #[prost(string, tag = "4")]
    pub leader_id: String,
    #[prost(message, repeated, tag = "5")]
    pub known_peers: Vec<PeerInfo>,
}

// ===== Health Check Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct HealthCheckRequest {
    #[prost(string, tag = "1")]
    pub requester_id: String,
    #[prost(int64, tag = "2")]
    pub timestamp: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, prost::Enumeration)]
#[repr(i32)]
pub enum NodeStatus {
    Unknown = 0,
    Healthy = 1,
    Degraded = 2,
    Unhealthy = 3,
    Offline = 4,
}

impl Default for NodeStatus {
    fn default() -> Self {
        NodeStatus::Unknown
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct SystemMetrics {
    #[prost(float, tag = "1")]
    pub cpu_usage_percent: f32,
    #[prost(uint64, tag = "2")]
    pub memory_used_mb: u64,
    #[prost(uint64, tag = "3")]
    pub memory_total_mb: u64,
    #[prost(float, tag = "4")]
    pub disk_usage_percent: f32,
    #[prost(uint32, tag = "5")]
    pub active_connections: u32,
    #[prost(uint64, tag = "6")]
    pub tasks_processed: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct HealthCheckResponse {
    #[prost(bool, tag = "1")]
    pub healthy: bool,
    #[prost(string, tag = "2")]
    pub node_id: String,
    #[prost(enumeration = "NodeStatus", tag = "3")]
    pub status: i32,
    #[prost(message, tag = "4")]
    pub metrics: Option<SystemMetrics>,
    #[prost(int64, tag = "5")]
    pub uptime_seconds: i64,
}

// ===== Event Streaming Messages =====

#[derive(Clone, PartialEq, Message)]
pub struct EventSubscriptionRequest {
    #[prost(string, tag = "1")]
    pub subscriber_id: String,
    #[prost(string, repeated, tag = "2")]
    pub event_types: Vec<String>,
    #[prost(bool, tag = "3")]
    pub include_history: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct ClusterEvent {
    #[prost(string, tag = "1")]
    pub event_id: String,
    #[prost(string, tag = "2")]
    pub event_type: String,
    #[prost(int64, tag = "3")]
    pub timestamp: i64,
    #[prost(string, tag = "4")]
    pub source_node_id: String,
    #[prost(bytes, tag = "5")]
    pub data: Vec<u8>,
    #[prost(uint64, tag = "6")]
    pub term: u64,
}

// ===== Common Types =====

#[derive(Clone, PartialEq, Message)]
pub struct ErrorResponse {
    #[prost(string, tag = "1")]
    pub error_code: String,
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(map = "string, string", tag = "3")]
    pub details: HashMap<String, String>,
}

// ===== Service Traits (tonic-generated equivalents) =====

/// Cluster node communication service
#[tonic::async_trait]
pub trait ClusterNodeService: Clone + Send + Sync + 'static {
    /// Heartbeat - leader to followers
    async fn heartbeat(
        &self,
        request: tonic::Request<HeartbeatRequest>,
    ) -> Result<tonic::Response<HeartbeatResponse>, tonic::Status>;
    /// Vote request - candidate to voters
    async fn request_vote(
        &self,
        request: tonic::Request<VoteRequest>,
    ) -> Result<tonic::Response<VoteResponse>, tonic::Status>;
    /// State synchronization
    async fn sync_state(
        &self,
        request: tonic::Request<StateSyncRequest>,
    ) -> Result<tonic::Response<StateSyncResponse>, tonic::Status>;
    /// Task distribution
    async fn distribute_task(
        &self,
        request: tonic::Request<TaskDistributionRequest>,
    ) -> Result<tonic::Response<TaskDistributionResponse>, tonic::Status>;
    /// Node registration
    async fn register_node(
        &self,
        request: tonic::Request<NodeRegistrationRequest>,
    ) -> Result<tonic::Response<NodeRegistrationResponse>, tonic::Status>;
    /// Health check
    async fn health_check(
        &self,
        request: tonic::Request<HealthCheckRequest>,
    ) -> Result<tonic::Response<HealthCheckResponse>, tonic::Status>;
    /// Stream cluster events
    type StreamEventsStream: tonic::codec::Streaming<ClusterEvent>;
    async fn stream_events(
        &self,
        request: tonic::Request<EventSubscriptionRequest>,
    ) -> Result<tonic::Response<Self::StreamEventsStream>, tonic::Status>;
}

/// Wrapper to use pre-generated types with the tonic service server
pub struct ClusterNodeServiceServer<T: ClusterNodeService> {
    inner: T,
}

impl<T: ClusterNodeService> ClusterNodeServiceServer<T> {
    pub fn new(service: T) -> Self {
        Self { inner: service }
    }

    pub fn into_router(self) -> tonic::service::Routes {
        tonic::service::Routes::new(self.inner)
    }
}

impl<T: ClusterNodeService + Send + Sync + 'static> tonic::service::NamedService
    for ClusterNodeServiceServer<T>
{
    const NAME: &'static str = "distributed.ClusterNodeService";
}
