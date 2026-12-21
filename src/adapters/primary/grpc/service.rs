//! The `UI` service: translates each RPC into a call on an application
//! handler. No policy lives here.

use std::pin::Pin;

use tokio_stream::Stream;
use tonic::{Request, Response, Status};

use super::link_stream::LinkStream;
use super::{pb, stats, subscribe};
use crate::adapters::secondary::daemon_link::DaemonLinkAdapter;
use crate::application::ask_rule::{AskRule, Clock, PromptGateway};
use crate::application::ingest_stats::{IngestStats, StatsSink};
use crate::application::record_alert::{AlertRecord, AlertSink, RecordAlert};
use crate::application::sync_config::{ConfigSink, SyncConfig};
use crate::domain::connection::Connection;

/// The concrete handlers behind the RPCs, built once at startup.
#[derive(Debug)]
pub struct UiService<P, S, C, A, K>
where
    P: PromptGateway,
    S: StatsSink,
    C: ConfigSink,
    A: AlertSink,
    K: Clock,
{
    ask: AskRule<P, K>,
    ingest: IngestStats<S>,
    sync: SyncConfig<C>,
    alerts: RecordAlert<A>,
    link: DaemonLinkAdapter,
}

impl<P, S, C, A, K> UiService<P, S, C, A, K>
where
    P: PromptGateway,
    S: StatsSink,
    C: ConfigSink,
    A: AlertSink,
    K: Clock,
{
    /// Assemble the service from its handlers and the shared daemon link.
    pub const fn new(
        ask: AskRule<P, K>,
        ingest: IngestStats<S>,
        sync: SyncConfig<C>,
        alerts: RecordAlert<A>,
        link: DaemonLinkAdapter,
    ) -> Self {
        Self {
            ask,
            ingest,
            sync,
            alerts,
            link,
        }
    }

    /// The link used for the `Notifications` stream.
    #[must_use]
    pub fn link(&self) -> DaemonLinkAdapter {
        self.link.clone()
    }
}

type NotificationStream = Pin<Box<dyn Stream<Item = Result<pb::Notification, Status>> + Send>>;

#[tonic::async_trait]
impl<P, S, C, A, K> pb::ui_server::Ui for UiService<P, S, C, A, K>
where
    P: PromptGateway + Send + Sync + 'static,
    S: StatsSink + Send + Sync + 'static,
    C: ConfigSink + Send + Sync + 'static,
    A: AlertSink + Send + Sync + 'static,
    K: Clock + Send + Sync + 'static,
{
    async fn ping(
        &self,
        request: Request<pb::PingRequest>,
    ) -> Result<Response<pb::PingReply>, Status> {
        let request = request.into_inner();
        if let Some(statistics) = request.stats {
            let (snapshot, events) = stats::split(statistics);
            self.ingest.handle(snapshot, events);
        }
        Ok(Response::new(pb::PingReply { id: request.id }))
    }

    async fn ask_rule(
        &self,
        request: Request<pb::Connection>,
    ) -> Result<Response<pb::Rule>, Status> {
        let conn = Connection::try_from(request.into_inner())?;
        let answer = self
            .ask
            .handle(conn)
            .await
            .map_err(|e| Status::failed_precondition(e.to_string()))?;
        Ok(Response::new(pb::Rule::from(&answer.rule)))
    }

    async fn subscribe(
        &self,
        request: Request<pb::ClientConfig>,
    ) -> Result<Response<pb::ClientConfig>, Status> {
        let request = request.into_inner();
        let reply = subscribe::reply(&request);
        self.sync.handle(subscribe::snapshot(request));
        Ok(Response::new(reply))
    }

    type NotificationsStream = NotificationStream;

    async fn notifications(
        &self,
        request: Request<tonic::Streaming<pb::NotificationReply>>,
    ) -> Result<Response<Self::NotificationsStream>, Status> {
        let attachment = self.link.attach();
        let stream = LinkStream::new(request.into_inner(), attachment, self.link.clone());
        Ok(Response::new(Box::pin(stream)))
    }

    async fn post_alert(
        &self,
        request: Request<pb::Alert>,
    ) -> Result<Response<pb::MsgResponse>, Status> {
        let alert = request.into_inner();
        let id = alert.id;
        let record: AlertRecord = AlertRecord::try_from(alert).map_err(Status::from)?;
        self.alerts.handle(record);
        Ok(Response::new(pb::MsgResponse { id }))
    }
}
