use serde::{Deserialize, Serialize};

use crate::services::models::{InstanceRow, IpAddressRow, NodeRow};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstancePingJob {
    pub id: i32,
    pub ip: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge: Option<String>,
}

pub fn instance_ping_job(
    id: i32,
    inst: &InstanceRow,
    node: &NodeRow,
    ip_addr: Option<&IpAddressRow>,
) -> InstancePingJob {
    if inst.r#type != "KVM_IPV4" {
        return InstancePingJob {
            id,
            ip: node.public_ip.clone(),
            kind: "nat".to_string(),
            mac: None,
            gateway: None,
            bridge: None,
        };
    }
    let mut job = InstancePingJob {
        id,
        ip: ip_addr.map(|a| a.address.clone()).unwrap_or_default(),
        kind: "dedicated".to_string(),
        mac: None,
        gateway: None,
        bridge: None,
    };
    if node.public_nic_mode == "BRIDGED" {
        if let Some(parent) = node.public_nic_parent.as_deref().filter(|s| !s.is_empty()) {
            job.mac = inst.mac_address.clone();
            job.gateway = ip_addr.and_then(|a| a.gateway.clone());
            job.bridge = Some(parent.to_string());
        }
    }
    job
}
