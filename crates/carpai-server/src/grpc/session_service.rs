//! Session CRUD RPC handler — backed by in-memory store + optional DB

use crate::grpc::carpai::session::{
    session_service_server::{SessionService, SessionServiceServer},
    CreateSessionRequest, SessionResponse, GetSessionRequest,
    ListSessionsRequest, ListSessionsResponse, DeleteSessionRequest,
    DeleteSessionResponse, UpdateSessionRequest,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tonic::{Request, Response, Status};
use tracing::info;

use crate::observability::tracing::trace_grpc_call;

/// In-memory session store (shared across gRPC handlers)
type SessionStore = Arc<RwLock<HashMap<String, SessionRecord>>>;

#[derive(Debug, Clone)]
struct SessionRecord {
    id: String,
    name: String,
    created_at: u64,
    updated_at: u64,
    metadata: HashMap<String, String>,
}

#[derive(Clone)]
pub struct SessionServiceImpl {
    store: SessionStore,
}

impl SessionServiceImpl {
    pub fn new() -> Self {
        Self { store: Arc::new(RwLock::new(HashMap::new())) }
    }

    fn to_response(rec: &SessionRecord) -> SessionResponse {
        SessionResponse {
            id: rec.id.clone(),
            title: rec.name.clone(),
            created_at: rec.created_at.to_string(),
            updated_at: rec.updated_at.to_string(),
            metadata: rec.metadata.clone(),
        }
    }
}

#[tonic::async_trait]
impl SessionService for SessionServiceImpl {
    async fn create_session(
        &self,
        request: Request<CreateSessionRequest>,
    ) -> Result<Response<SessionResponse>, Status> {
        let _span = trace_grpc_call("session", "create_session");
        let req = request.into_inner();
        let id = uuid::Uuid::new_v4().to_string();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let record = SessionRecord {
            id: id.clone(),
            title: req.title,
            created_at: now,
            updated_at: now,
            metadata: req.metadata,
        };

        let mut store = self.store.write().await;
        store.insert(id, record.clone());
        info!("Session created: {}", record.id);

        Ok(Response::new(Self::to_response(&record)))
    }

    async fn get_session(
        &self,
        request: Request<GetSessionRequest>,
    ) -> Result<Response<SessionResponse>, Status> {
        let req = request.into_inner();
        let store = self.store.read().await;
        match store.get(&req.session_id) {
            Some(rec) => Ok(Response::new(Self::to_response(rec))),
            None => Err(Status::not_found(format!(
                "Session {} not found", req.session_id
            ))),
        }
    }

    async fn list_sessions(
        &self,
        _request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        let store = self.store.read().await;
        let sessions: Vec<SessionResponse> = store.values().map(Self::to_response).collect();
        let total = sessions.len() as i32;
        let limit = 100i32;
        let offset = 0i32;

        Ok(Response::new(ListSessionsResponse {
            sessions,
            total,
            limit,
            offset,
        }))
    }

    async fn delete_session(
        &self,
        request: Request<DeleteSessionRequest>,
    ) -> Result<Response<DeleteSessionResponse>, Status> {
        let req = request.into_inner();
        let mut store = self.store.write().await;
        if store.remove(&req.session_id).is_some() {
            info!("Session deleted: {}", req.session_id);
            Ok(Response::new(DeleteSessionResponse { success: true }))
        } else {
            Ok(Response::new(DeleteSessionResponse { success: false }))
        }
    }

    async fn update_session(
        &self,
        request: Request<UpdateSessionRequest>,
    ) -> Result<Response<SessionResponse>, Status> {
        let req = request.into_inner();
        let mut store = self.store.write().await;
        match store.get_mut(&req.session_id) {
            Some(rec) => {
                if !req.title.is_empty() {
                    rec.name = req.title.clone();
                }
                if !req.metadata.is_empty() {
                    rec.metadata.extend(req.metadata);
                }
                rec.updated_at = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                info!("Session updated: {}", rec.id);
                Ok(Response::new(Self::to_response(rec)))
            }
            None => Err(Status::not_found(format!(
                "Session {} not found", req.session_id
            ))),
        }
    }
}

pub fn create_session_service() -> SessionServiceServer<SessionServiceImpl> {
    SessionServiceServer::new(SessionServiceImpl::new())
}
