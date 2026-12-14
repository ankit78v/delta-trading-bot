pub mod pb {
    tonic::include_proto!("delta.trading.v1");
}

use pb::strategy_service_client::StrategyServiceClient;
use pb::{
    AnalyzeMarketRequest, BacktestRequest, BacktestResponse, HealthRequest, HealthResponse,
    SignalResponse,
};
use std::time::Duration;
use tokio::sync::Mutex;
use tonic::transport::{Channel, Endpoint};
use tracing::{info, warn};

pub struct StrategyGrpcClient {
    endpoint_url: String,
    timeout: Duration,
    client: Mutex<Option<StrategyServiceClient<Channel>>>,
}

impl StrategyGrpcClient {
    pub fn new(endpoint_url: impl Into<String>, timeout_secs: u64) -> Self {
        Self {
            endpoint_url: endpoint_url.into(),
            timeout: Duration::from_secs(timeout_secs.max(2)),
            client: Mutex::new(None),
        }
    }

    async fn get_or_connect(&self) -> anyhow::Result<StrategyServiceClient<Channel>> {
        let mut guard = self.client.lock().await;
        if let Some(existing) = guard.as_ref() {
            return Ok(existing.clone());
        }

        let endpoint = Endpoint::from_shared(self.endpoint_url.clone())?
            .connect_timeout(Duration::from_secs(5))
            .timeout(self.timeout)
            .tcp_keepalive(Some(Duration::from_secs(30)));

        let channel = endpoint.connect().await?;
        let client = StrategyServiceClient::new(channel);
        *guard = Some(client.clone());
        info!(endpoint = %self.endpoint_url, "gRPC connection to Python Strategy Engine established");
        Ok(client)
    }

    async fn reset_connection(&self) {
        let mut guard = self.client.lock().await;
        *guard = None;
    }

    pub async fn wait_until_healthy(&self, max_attempts: usize) -> anyhow::Result<HealthResponse> {
        for attempt in 1..=max_attempts {
            match self.health_check().await {
                Ok(resp) if resp.healthy => return Ok(resp),
                Ok(resp) => {
                    warn!(attempt, ?resp, "Python Strategy Engine reported unhealthy");
                }
                Err(err) => {
                    warn!(attempt, error = %err, "Waiting for Python Strategy Engine gRPC readiness");
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        anyhow::bail!(
            "Python Strategy Engine failed health checks after {max_attempts} attempts at {}",
            self.endpoint_url
        )
    }

    pub async fn health_check(&self) -> anyhow::Result<HealthResponse> {
        let mut client = self.get_or_connect().await?;
        let mut req = tonic::Request::new(HealthRequest {
            requester: "rust-execution-engine".to_string(),
        });
        req.set_timeout(self.timeout);

        match client.health_check(req).await {
            Ok(resp) => Ok(resp.into_inner()),
            Err(status) => {
                self.reset_connection().await;
                Err(anyhow::anyhow!("gRPC HealthCheck error: {status}"))
            }
        }
    }

    pub async fn analyze_market(
        &self,
        payload: AnalyzeMarketRequest,
    ) -> anyhow::Result<SignalResponse> {
        let mut last_err = None;
        for attempt in 0..2 {
            let mut client = self.get_or_connect().await?;
            let mut req = tonic::Request::new(payload.clone());
            req.set_timeout(self.timeout);

            match client.analyze_market(req).await {
                Ok(resp) => return Ok(resp.into_inner()),
                Err(status) => {
                    warn!(attempt = attempt + 1, status = %status, "AnalyzeMarket gRPC call failed, resetting channel");
                    self.reset_connection().await;
                    last_err = Some(status);
                }
            }
        }
        Err(anyhow::anyhow!(
            "AnalyzeMarket failed after reconnect: {:?}",
            last_err
        ))
    }

    pub async fn run_backtest(
        &self,
        payload: BacktestRequest,
    ) -> anyhow::Result<BacktestResponse> {
        let mut client = self.get_or_connect().await?;
        let mut req = tonic::Request::new(payload);
        req.set_timeout(Duration::from_secs(120));

        match client.run_backtest(req).await {
            Ok(resp) => Ok(resp.into_inner()),
            Err(status) => {
                self.reset_connection().await;
                Err(anyhow::anyhow!("RunBacktest gRPC error: {status}"))
            }
        }
    }
}
