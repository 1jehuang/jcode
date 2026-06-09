//! Health check service (gRPC health protocol)

use crate::grpc::carpai::health::{
    health_server::{Health, HealthServer},
    HealthCheckRequest, HealthCheckResponse,
    health_check_response::ServingStatus,
};
use tonic::{Request, Response, Status};
use tracing::info;
use futures::StreamExt;

#[derive(Debug, Default, Clone)]
pub struct HealthServiceImpl;

#[tonic::async_trait]
impl Health for HealthServiceImpl {
    async fn check(
        &self,
        request: Request<HealthCheckRequest>,
    ) -> Result<Response<HealthCheckResponse>, Status> {
        info!("Received health check request for service: {}", request.get_ref().service);
        Ok(Response::new(HealthCheckResponse {
            status: ServingStatus::Serving as i32,
        }))
    }

    type WatchStream = std::pin::Pin<Box<dyn tokio_stream::Stream<Item = Result<HealthCheckResponse, Status>> + Send + 'static>>;

    async fn watch(
        &self,
        _request: Request<HealthCheckRequest>,
    ) -> Result<Response<Self::WatchStream>, Status> {
        info!("Starting health watch stream");
        // Streaming health check: emit Serving status every 5 seconds
        let stream = tokio_stream::wrappers::IntervalStream::new(
            tokio::time::interval(std::time::Duration::from_secs(5))
        )
        .map(|_| {
            Ok(HealthCheckResponse {
                status: ServingStatus::Serving as i32,
            })
        });
        Ok(Response::new(Box::pin(stream)))
    }
}

pub fn create_health_service() -> HealthServer<HealthServiceImpl> {
    HealthServer::new(HealthServiceImpl)
}
