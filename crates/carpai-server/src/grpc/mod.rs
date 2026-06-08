//! gRPC server implementation

// Include generated protobuf code
pub mod carpai {
    pub mod agent {
        tonic::include_proto!("carpai.agent");
    }
    pub mod session {
        tonic::include_proto!("carpai.session");
    }
    pub mod tool {
        tonic::include_proto!("carpai.tool");
    }
    pub mod health {
        tonic::include_proto!("carpai.health");
    }
    pub mod skill {
        tonic::include_proto!("carpai.skill");
    }
}

pub mod server;
pub mod agent_service;
pub mod session_service;
pub mod tool_service;
pub mod health_service;
pub mod skill_service;

pub mod refactor_handlers;
pub mod joycode_handlers;
pub mod joycode_handlers_p2;
pub mod joycode_handlers_p3;
pub mod joycode_handlers_p4;

pub use server::{grpc_server, grpc_server_with_ctx};
