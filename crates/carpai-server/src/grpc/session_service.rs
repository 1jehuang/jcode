//! Session service — CRUD for chat sessions

use crate::grpc::carpai::session::{
    session_service_server::SessionService,
    CreateSessionRequest, GetSessionRequest, ListSessionsRequest, ListSessionsResponse,
    DeleteSessionRequest, DeleteSessionResponse, UpdateSessionRequest, SessionResponse,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tonic::{Request, Response, Status};
use tracing::info;

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub status: String,
    pub model: Option<String>,
    pub metadata: HashMap<String, String>,
    pub message_count: i32,
    pub tenant_id: Option<String>,
}

pub struct SessionServiceImpl {
    store: Arc<RwLock<HashMap<String, SessionRecord>>>,
}

impl SessionServiceImpl {
    pub fn new() -> Self {
        Self { store: Arc::new(RwLock::new(HashMap::new())) }
    }

    fn to_response(rec: &SessionRecord) -> SessionResponse {
        SessionResponse {
            id: rec.id.clone(),
            title: rec.title.clone(),
            created_at: rec.created_at.clone(),
            updated_at: rec.updated_at.clone(),
            status: rec.status.clone(),
            model: rec.model.clone(),
            metadata: rec.metadata.clone(),
            message_count: rec.message_count,
            tenant_id: rec.tenant_id.clone(),
        }
    }
}

#[tonic::async_trait]
impl SessionService for SessionServiceImpl {
    async fn create_session(
        &self,
        request: Request<CreateSessionRequest>,
    ) -> Result<Response<SessionResponse>, Status> {
        let req = request.into_inner();
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let rec = SessionRecord {
            id: id.clone(),
            title: req.title.clone(),
            created_at: now.clone(),
            updated_at: now,
            status: "active".to_string(),
            model: req.model.clone(),
            metadata: req.metadata.clone(),
            message_count: 0,
            tenant_id: req.tenant_id.clone(),
        };
        let resp = Self::to_response(&rec);
        self.store.write().await.insert(id, rec);
        info!("Session created: {} ({})", resp.id, resp.title);
        Ok(Response::new(resp))
    }

    async fn get_session(
        &self,
        request: Request<GetSessionRequest>,
    ) -> Result<Response<SessionResponse>, Status> {
        let req = request.into_inner();
        let store = self.store.read().await;
        match store.get(&req.session_id) {
            Some(rec) => Ok(Response::new(Self::to_response(rec))),
            None => Err(Status::not_found("Session not found")),
        }
    }

    async fn list_sessions(
        &self,
        _request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        let store = self.store.read().await;
        let sessions: Vec<SessionResponse> = store.values().map(Self::to_response).collect();
        let total = sessions.len() as i32;
        Ok(Response::new(ListSessionsResponse {
            sessions,
            total,
            limit: 100,
            offset: 0,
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
                if let Some(title) = &req.title {
                    if !title.is_empty() { rec.title = title.clone(); }
                }
                if !req.metadata.is_empty() {
                    rec.metadata.extend(req.metadata.clone());
                }
                if let Some(status) = &req.status {
                    if !status.is_empty() { rec.status = status.clone(); }
                }
                rec.updated_at = chrono::Utc::now().to_rfc3339();
                info!("Session updated: {}", req.session_id);
                Ok(Response::new(Self::to_response(rec)))
            }
            None => Err(Status::not_found("Session not found")),
        }
    }
}

/// Create session service without ServerContext (for testing / legacy)
pub fn create_session_service() -> tonic::service::Routes {
    tonic::service::Routes::new(
        SessionServiceServer::new(SessionServiceImpl::new())
    )
}
