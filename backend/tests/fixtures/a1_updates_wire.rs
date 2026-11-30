use std::net::SocketAddr;

use prost::Message;
use tonic::transport::Channel;

// Only fields with assigned tags in the adopted design. Keep records as bytes so
// the test compiles with the old generated client without assigning record field numbers.
#[derive(Clone, PartialEq, Message)]
struct UpdatesV1 {
  #[prost(string, tag = "1")]
  slug:    String,
  #[prost(int64, optional, tag = "2")]
  epoch:   Option<i64>,
  #[prost(int64, optional, tag = "3")]
  after:   Option<i64>,
  #[prost(uint32, tag = "4")]
  version: u32,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Window {
  #[prost(int64, tag = "2")]
  pub(super) epoch:            i64,
  #[prost(bool, tag = "3")]
  pub(super) reset:            bool,
  #[prost(bytes = "vec", repeated, tag = "7")]
  pub(super) records:          Vec<Vec<u8>>,
  #[prost(uint32, tag = "8")]
  pub(super) version:          u32,
  #[prost(int64, tag = "9")]
  pub(super) oldest:           i64,
  #[prost(int64, tag = "10")]
  pub(super) next:             i64,
  #[prost(bool, tag = "11")]
  pub(super) omitted:          bool,
  #[prost(message, optional, tag = "13")]
  pub(super) last_success_at:  Option<prost_types::Timestamp>,
  #[prost(bool, tag = "14")]
  pub(super) tail_unconfirmed: bool,
}

pub(super) fn v1_request(slug: &str) -> super::GetRunUpdatesRequest {
  let wire = UpdatesV1 { slug: slug.into(), epoch: None, after: None, version: 1 };
  super::GetRunUpdatesRequest::decode(wire.encode_to_vec().as_slice()).expect("v1 request")
}

pub(super) async fn poll_run(
  address: SocketAddr,
  slug: &str,
  cursor: Option<(i64, i64)>,
) -> Result<Window, tonic::Status> {
  let channel = Channel::from_shared(format!("http://{address}")).unwrap().connect().await.unwrap();
  let mut rpc = tonic::client::Grpc::new(channel);
  rpc.ready().await.expect("GetRunUpdates ready");
  let path = tonic::codegen::http::uri::PathAndQuery::from_static("/takt_dash.v1.TaktDashService/GetRunUpdates");
  let (epoch, after) = cursor.unzip();
  let request = tonic::Request::new(UpdatesV1 { slug: slug.into(), version: 1, epoch, after });
  rpc.unary(request, path, tonic_prost::ProstCodec::default()).await.map(tonic::Response::into_inner)
}
