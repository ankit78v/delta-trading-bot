use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::path::PathBuf;
use thiserror::Error;
use url::Url;

#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.trim().is_empty()
    }

    pub fn masked(&self) -> String {
        let len = self.0.len();
        if len <= 4 {
            "****".to_string()
        } else {
            format!("{}****{}", &self.0[..2], &self.0[len - 2..])
        }
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradingMode {
    Backtest,
    Paper,
    Live,
}

impl TradingMode {
    pub fn parse(s: &str) -> Result<Self, ConfigError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "backtest" => Ok(Self::Backtest),
            "paper" => Ok(Self::Paper),
            "live" => Ok(Self::Live),
            other => Err(ConfigError::InvalidValue {
                key: "TRADING_MODE".into(),
                message: format!(
                    "unsupported trading mode '{other}'; expected backtest, paper, or live"
                ),
            }),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Backtest => "BACKTEST",
            Self::Paper => "PAPER",
            Self::Live => "LIVE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlgoMode {
    Low,
    Medium,
    High,
    MaxHigh,
    UltraHigh,
    AutoSelect,
}

impl AlgoMode {
    pub fn parse(s: &str) -> Result<Self, ConfigError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Ok(Self::Low),
            "medium" | "med" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "max_high" | "max-high" | "maxhigh" => Ok(Self::MaxHigh),
            "ultra_high" | "ultra-high" | "ultrahigh" => Ok(Self::UltraHigh),
            "auto_select" | "auto-select" | "autoselect" | "auto" => Ok(Self::AutoSelect),
            other => Err(ConfigError::InvalidValue {
                key: "ALGO_MODE".into(),
                message: format!(
                    "unsupported algo mode '{other}'; expected low, medium, high, max_high, ultra_high, or auto_select"
                ),
            }),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
            Self::MaxHigh => "MAX_HIGH",
            Self::UltraHigh => "ULTRA_HIGH",
            Self::AutoSelect => "AUTO_SELECT",
        }
    }

    pub fn min_net_risk_reward(&self) -> f64 {
        match self {
            Self::Low => 1.00,
            Self::Medium => 0.90,
            Self::High => 0.85,
            Self::MaxHigh => 0.80,
            Self::UltraHigh => 0.65,
            Self::AutoSelect => 0.65,
        }
    }

    pub fn defaults(&self) -> AlgoProfileDefaults {
        match self {
            Self::Low => AlgoProfileDefaults {
                risk_per_trade_pct: 0.25,
                max_capital_utilization_pct: 15.0,
                reserve_balance_pct: 65.0,
                max_daily_loss_pct: 1.0,
                max_drawdown_pct: 6.0,
                max_open_positions: 6,
                max_leverage: 1,
                max_consecutive_losses: 2,
                max_correlated_positions: 4,
                max_portfolio_risk_pct: 1.5,
                min_signal_confirmations: 4,
                min_adx: 16.0,
                cooldown_candles: 2,
                require_primary_trend: true,
                rsi_buy_min: 44.0,
                rsi_buy_max: 72.0,
                rsi_sell_min: 28.0,
                rsi_sell_max: 56.0,
                min_volume_ratio: 0.90,
                atr_sl_multiplier: 1.5,
                atr_tp_multiplier: 3.0,
                min_risk_reward: 1.8,
                break_even_trigger_r: 1.50,
                trailing_start_r: 1.95,
                trailing_atr_multiplier: 1.25,
            },
            Self::Medium => AlgoProfileDefaults {
                risk_per_trade_pct: 0.50,
                max_capital_utilization_pct: 25.0,
                reserve_balance_pct: 50.0,
                max_daily_loss_pct: 2.0,
                max_drawdown_pct: 10.0,
                max_open_positions: 8,
                max_leverage: 1,
                max_consecutive_losses: 3,
                max_correlated_positions: 5,
                max_portfolio_risk_pct: 4.0,
                min_signal_confirmations: 4,
                min_adx: 16.0,
                cooldown_candles: 1,
                require_primary_trend: true,
                rsi_buy_min: 42.0,
                rsi_buy_max: 76.0,
                rsi_sell_min: 24.0,
                rsi_sell_max: 58.0,
                min_volume_ratio: 0.85,
                atr_sl_multiplier: 1.4,
                atr_tp_multiplier: 2.8,
                min_risk_reward: 1.6,
                break_even_trigger_r: 1.50,
                trailing_start_r: 1.85,
                trailing_atr_multiplier: 1.20,
            },
            Self::High => AlgoProfileDefaults {
                risk_per_trade_pct: 0.75,
                max_capital_utilization_pct: 35.0,
                reserve_balance_pct: 35.0,
                max_daily_loss_pct: 2.5,
                max_drawdown_pct: 12.0,
                max_open_positions: 11,
                max_leverage: 2,
                max_consecutive_losses: 3,
                max_correlated_positions: 7,
                max_portfolio_risk_pct: 8.5,
                min_signal_confirmations: 4,
                min_adx: 16.0,
                cooldown_candles: 1,
                require_primary_trend: true,
                rsi_buy_min: 42.0,
                rsi_buy_max: 76.0,
                rsi_sell_min: 24.0,
                rsi_sell_max: 58.0,
                min_volume_ratio: 0.75,
                atr_sl_multiplier: 1.4,
                atr_tp_multiplier: 2.8,
                min_risk_reward: 1.6,
                break_even_trigger_r: 1.50,
                trailing_start_r: 1.85,
                trailing_atr_multiplier: 1.20,
            },
            Self::MaxHigh => AlgoProfileDefaults {
                risk_per_trade_pct: 1.0,
                max_capital_utilization_pct: 45.0,
                reserve_balance_pct: 45.0,
                max_daily_loss_pct: 3.0,
                max_drawdown_pct: 12.0,
                max_open_positions: 15,
                max_leverage: 2,
                max_consecutive_losses: 4,
                max_correlated_positions: 10,
                max_portfolio_risk_pct: 15.0,
                min_signal_confirmations: 4,
                min_adx: 14.0,
                cooldown_candles: 1,
                require_primary_trend: true,
                rsi_buy_min: 40.0,
                rsi_buy_max: 78.0,
                rsi_sell_min: 22.0,
                rsi_sell_max: 60.0,
                min_volume_ratio: 0.75,
                atr_sl_multiplier: 1.4,
                atr_tp_multiplier: 2.8,
                min_risk_reward: 1.6,
                break_even_trigger_r: 1.50,
                trailing_start_r: 1.85,
                trailing_atr_multiplier: 1.20,
            },
            Self::UltraHigh => AlgoProfileDefaults {
                risk_per_trade_pct: 0.50,
                max_capital_utilization_pct: 40.0,
                reserve_balance_pct: 45.0,
                max_daily_loss_pct: 3.0,
                max_drawdown_pct: 12.0,
                max_open_positions: 15,
                max_leverage: 2,
                max_consecutive_losses: 6,
                max_correlated_positions: 10,
                max_portfolio_risk_pct: 15.0,
                min_signal_confirmations: 4,
                min_adx: 12.0,
                cooldown_candles: 0,
                require_primary_trend: true,
                rsi_buy_min: 38.0,
                rsi_buy_max: 80.0,
                rsi_sell_min: 20.0,
                rsi_sell_max: 62.0,
                min_volume_ratio: 0.65,
                atr_sl_multiplier: 1.3,
                atr_tp_multiplier: 2.1,
                min_risk_reward: 1.4,
                break_even_trigger_r: 1.30,
                trailing_start_r: 1.50,
                trailing_atr_multiplier: 1.00,
            },
            Self::AutoSelect => AlgoProfileDefaults {
                risk_per_trade_pct: 1.0,
                max_capital_utilization_pct: 45.0,
                reserve_balance_pct: 45.0,
                max_daily_loss_pct: 3.0,
                max_drawdown_pct: 12.0,
                max_open_positions: 15,
                max_leverage: 2,
                max_consecutive_losses: 4,
                max_correlated_positions: 10,
                max_portfolio_risk_pct: 15.0,
                min_signal_confirmations: 4,
                min_adx: 12.0,
                cooldown_candles: 0,
                require_primary_trend: true,
                rsi_buy_min: 38.0,
                rsi_buy_max: 80.0,
                rsi_sell_min: 20.0,
                rsi_sell_max: 62.0,
                min_volume_ratio: 0.65,
                atr_sl_multiplier: 1.4,
                atr_tp_multiplier: 2.8,
                min_risk_reward: 1.35,
                break_even_trigger_r: 1.50,
                trailing_start_r: 1.85,
                trailing_atr_multiplier: 1.20,
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AlgoProfileDefaults {
    pub risk_per_trade_pct: f64,
    pub max_capital_utilization_pct: f64,
    pub reserve_balance_pct: f64,
    pub max_daily_loss_pct: f64,
    pub max_drawdown_pct: f64,
    pub max_open_positions: usize,
    pub max_leverage: u32,
    pub max_consecutive_losses: u32,
    pub max_correlated_positions: usize,
    pub max_portfolio_risk_pct: f64,
    pub min_signal_confirmations: i32,
    pub min_adx: f64,
    pub cooldown_candles: i32,
    pub require_primary_trend: bool,
    pub rsi_buy_min: f64,
    pub rsi_buy_max: f64,
    pub rsi_sell_min: f64,
    pub rsi_sell_max: f64,
    pub min_volume_ratio: f64,
    pub atr_sl_multiplier: f64,
    pub atr_tp_multiplier: f64,
    pub min_risk_reward: f64,
    pub break_even_trigger_r: f64,
    pub trailing_start_r: f64,
    pub trailing_atr_multiplier: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Timeframe {
    M1,
    M5,
    M15,
    H1,
    H4,
}

impl Timeframe {
    pub fn parse(s: &str) -> Result<Self, ConfigError> {
        match s.trim().to_ascii_lowercase().as_str() {
            "1m" => Ok(Self::M1),
            "5m" => Ok(Self::M5),
            "15m" => Ok(Self::M15),
            "1h" => Ok(Self::H1),
            "4h" => Ok(Self::H4),
            other => Err(ConfigError::InvalidValue {
                key: "TRADING_TIMEFRAME".into(),
                message: format!("unsupported timeframe '{other}'; allowed: 1m, 5m, 15m, 1h, 4h"),
            }),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::M1 => "1m",
            Self::M5 => "5m",
            Self::M15 => "15m",
            Self::H1 => "1h",
            Self::H4 => "4h",
        }
    }

    pub fn seconds(&self) -> i64 {
        match self {
            Self::M1 => 60,
            Self::M5 => 300,
            Self::M15 => 900,
            Self::H1 => 3600,
            Self::H4 => 14_400,
        }
    }

    pub fn ws_channel(&self) -> String {
        format!("candlestick_{}", self.as_str())
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    MissingEnv(String),
    #[error("invalid configuration for {key}: {message}")]
    InvalidValue { key: String, message: String },
    #[error("security/safety policy violation: {0}")]
    SafetyViolation(String),
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub delta_api_key: SecretString,
    pub delta_api_secret: SecretString,
    pub delta_base_url: String,
    pub delta_public_ws_url: String,
    pub delta_ws_url: String,

    pub trading_mode: TradingMode,
    pub enable_live_trading: bool,
    pub algo_mode: AlgoMode,

    pub auto_fetch_balance: bool,
    pub balance_refresh_seconds: u64,
    pub balance_stale_seconds: u64,

    pub auto_position_sizing: bool,
    pub risk_per_trade_pct: f64,
    pub max_capital_utilization_pct: f64,
    pub reserve_balance_pct: f64,
    pub auto_compound_profits: bool,
    pub compound_unrealized_profits: bool,

    pub max_daily_loss_pct: f64,
    pub max_drawdown_pct: f64,
    pub max_open_positions: usize,
    pub max_leverage: u32,
    pub max_consecutive_losses: u32,
    pub max_correlated_positions: usize,
    pub max_portfolio_risk_pct: f64,
    pub max_exposure_per_symbol_pct: f64,
    pub cooldown_after_loss_seconds: u64,
    pub enable_emergency_kill_switch: bool,
    pub kill_switch_file: PathBuf,

    pub trading_symbols: Vec<String>,
    pub trading_timeframes: Vec<Timeframe>,
    pub strategy_name: String,
    pub use_closed_candles_only: bool,
    pub candle_history_limit: usize,
    pub min_signal_confirmations: i32,
    pub min_adx: f64,
    pub cooldown_candles: i32,
    pub require_primary_trend: bool,
    pub enable_ai_assist: bool,
    pub rsi_buy_min: f64,
    pub rsi_buy_max: f64,
    pub rsi_sell_min: f64,
    pub rsi_sell_max: f64,
    pub min_volume_ratio: f64,
    pub atr_sl_multiplier: f64,
    pub atr_tp_multiplier: f64,
    pub min_risk_reward: f64,

    pub stop_loss_enabled: bool,
    pub take_profit_enabled: bool,
    pub trailing_stop_enabled: bool,
    pub break_even_enabled: bool,
    pub partial_tp_enabled: bool,
    pub break_even_trigger_r: f64,
    pub trailing_start_r: f64,
    pub trailing_atr_multiplier: f64,
    pub stop_trigger_method: String,

    pub default_order_type: String,
    pub order_timeout_seconds: u64,
    pub request_timeout_seconds: u64,
    pub market_data_stale_seconds: u64,
    pub estimated_slippage_bps: f64,
    pub taker_fee_rate: f64,
    pub maker_fee_rate: f64,
    pub funding_rate_bps: f64,

    pub python_grpc_host: String,
    pub python_grpc_port: u16,
    pub grpc_timeout_seconds: u64,

    pub backtest_candles: usize,
    pub backtest_train_ratio: f64,
    pub backtest_initial_capital: f64,

    pub log_level: String,
    pub log_dir: PathBuf,
    pub database_url: String,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|k| env::var(k).ok())
    }

    pub fn from_lookup<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get_non_empty = |k: &str| -> Option<String> {
            lookup(k).and_then(|v| {
                let t = v.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            })
        };

        let get_str = |k: &str, default: Option<&str>| -> Result<String, ConfigError> {
            match lookup(k) {
                Some(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
                Some(_) | None => default
                    .map(|d| d.to_string())
                    .ok_or_else(|| ConfigError::MissingEnv(k.to_string())),
            }
        };

        let get_bool = |k: &str, default: bool| -> Result<bool, ConfigError> {
            match get_non_empty(k) {
                Some(v) => match v.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => Ok(true),
                    "false" | "0" | "no" => Ok(false),
                    other => Err(ConfigError::InvalidValue {
                        key: k.to_string(),
                        message: format!("invalid boolean '{other}'"),
                    }),
                },
                None => Ok(default),
            }
        };

        let get_f64 = |k: &str, default: f64| -> Result<f64, ConfigError> {
            match get_non_empty(k) {
                Some(v) => v.parse::<f64>().map_err(|_| ConfigError::InvalidValue {
                    key: k.to_string(),
                    message: format!("invalid float '{v}'"),
                }),
                None => Ok(default),
            }
        };

        let get_u64 = |k: &str, default: u64| -> Result<u64, ConfigError> {
            match get_non_empty(k) {
                Some(v) => v.parse::<u64>().map_err(|_| ConfigError::InvalidValue {
                    key: k.to_string(),
                    message: format!("invalid unsigned integer '{v}'"),
                }),
                None => Ok(default),
            }
        };

        let delta_api_key = SecretString::new(lookup("DELTA_API_KEY").unwrap_or_default().trim());
        let delta_api_secret =
            SecretString::new(lookup("DELTA_API_SECRET").unwrap_or_default().trim());
        let delta_base_url = get_str("DELTA_BASE_URL", Some("https://api.india.delta.exchange"))?
            .trim_end_matches('/')
            .to_string();
        let delta_public_ws_url = get_str(
            "DELTA_PUBLIC_WS_URL",
            Some("wss://public-socket.india.delta.exchange"),
        )?;
        let delta_ws_url = get_str("DELTA_WS_URL", Some("wss://socket.india.delta.exchange"))?;

        let trading_mode = TradingMode::parse(&get_str("TRADING_MODE", Some("paper"))?)?;
        let enable_live_trading = get_bool("ENABLE_LIVE_TRADING", false)?;

        let algo_mode = AlgoMode::parse(&get_str("ALGO_MODE", Some("medium"))?)?;
        let profile = algo_mode.defaults();

        let symbols_raw = get_str("TRADING_SYMBOLS", Some("BTCUSD,ETHUSD"))?;
        let trading_symbols: Vec<String> = symbols_raw
            .split(',')
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .collect();

        // Multi-timeframe support: e.g. TRADING_TIMEFRAME=5m,15m,1h
        let tf_raw = get_str("TRADING_TIMEFRAME", Some("5m,15m,1h"))?;
        let mut trading_timeframes = Vec::new();
        for part in tf_raw.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let tf = Timeframe::parse(trimmed)?;
            if !trading_timeframes.contains(&tf) {
                trading_timeframes.push(tf);
            }
        }

        let cfg = Self {
            delta_api_key,
            delta_api_secret,
            delta_base_url,
            delta_public_ws_url,
            delta_ws_url,
            trading_mode,
            enable_live_trading,
            algo_mode,
            auto_fetch_balance: get_bool("AUTO_FETCH_BALANCE", true)?,
            balance_refresh_seconds: get_u64("BALANCE_REFRESH_SECONDS", 10)?,
            balance_stale_seconds: get_u64("BALANCE_STALE_SECONDS", 30)?,
            auto_position_sizing: get_bool("AUTO_POSITION_SIZING", true)?,
            risk_per_trade_pct: get_f64("RISK_PER_TRADE", profile.risk_per_trade_pct)?,
            max_capital_utilization_pct: get_f64(
                "MAX_CAPITAL_UTILIZATION",
                profile.max_capital_utilization_pct,
            )?,
            reserve_balance_pct: get_f64(
                "RESERVE_BALANCE_PERCENT",
                profile.reserve_balance_pct,
            )?,
            auto_compound_profits: get_bool("AUTO_COMPOUND_PROFITS", true)?,
            compound_unrealized_profits: get_bool("COMPOUND_UNREALIZED_PROFITS", false)?,
            max_daily_loss_pct: get_f64("MAX_DAILY_LOSS", profile.max_daily_loss_pct)?,
            max_drawdown_pct: get_f64("MAX_DRAWDOWN_PERCENT", profile.max_drawdown_pct)?,
            max_open_positions: get_u64(
                "MAX_OPEN_POSITIONS",
                profile.max_open_positions as u64,
            )? as usize,
            max_leverage: get_u64("MAX_LEVERAGE", profile.max_leverage as u64)? as u32,
            max_consecutive_losses: get_u64(
                "MAX_CONSECUTIVE_LOSSES",
                profile.max_consecutive_losses as u64,
            )? as u32,
            max_correlated_positions: get_u64(
                "MAX_CORRELATED_POSITIONS",
                profile.max_correlated_positions as u64,
            )? as usize,
            max_portfolio_risk_pct: get_f64(
                "MAX_PORTFOLIO_RISK_PERCENT",
                profile.max_portfolio_risk_pct,
            )?,
            max_exposure_per_symbol_pct: get_f64("MAX_EXPOSURE_PER_SYMBOL_PERCENT", 25.0)?,
            cooldown_after_loss_seconds: get_u64("COOLDOWN_AFTER_LOSS_SECONDS", 180)?,
            enable_emergency_kill_switch: get_bool("ENABLE_EMERGENCY_KILL_SWITCH", true)?,
            kill_switch_file: PathBuf::from(get_str("KILL_SWITCH_FILE", Some("data/KILL_SWITCH"))?),
            trading_symbols,
            trading_timeframes,
            strategy_name: get_str("STRATEGY", Some("adaptive_quant"))?,
            use_closed_candles_only: get_bool("USE_CLOSED_CANDLES_ONLY", true)?,
            candle_history_limit: get_u64("CANDLE_HISTORY_LIMIT", 250)? as usize,
            min_signal_confirmations: get_u64(
                "MIN_SIGNAL_CONFIRMATIONS",
                profile.min_signal_confirmations as u64,
            )? as i32,
            min_adx: get_f64("MIN_ADX", profile.min_adx)?,
            cooldown_candles: get_u64("COOLDOWN_CANDLES", profile.cooldown_candles as u64)? as i32,
            require_primary_trend: get_bool(
                "REQUIRE_PRIMARY_TREND",
                profile.require_primary_trend,
            )?,
            enable_ai_assist: get_bool("ENABLE_AI_ASSIST", true)?,
            rsi_buy_min: get_f64("RSI_BUY_MIN", profile.rsi_buy_min)?,
            rsi_buy_max: get_f64("RSI_BUY_MAX", profile.rsi_buy_max)?,
            rsi_sell_min: get_f64("RSI_SELL_MIN", profile.rsi_sell_min)?,
            rsi_sell_max: get_f64("RSI_SELL_MAX", profile.rsi_sell_max)?,
            min_volume_ratio: get_f64("MIN_VOLUME_RATIO", profile.min_volume_ratio)?,
            atr_sl_multiplier: get_f64("ATR_SL_MULTIPLIER", profile.atr_sl_multiplier)?,
            atr_tp_multiplier: get_f64("ATR_TP_MULTIPLIER", profile.atr_tp_multiplier)?,
            min_risk_reward: get_f64("MIN_RISK_REWARD", profile.min_risk_reward)?,
            stop_loss_enabled: get_bool("STOP_LOSS_ENABLED", true)?,
            take_profit_enabled: get_bool("TAKE_PROFIT_ENABLED", true)?,
            trailing_stop_enabled: get_bool("TRAILING_STOP_ENABLED", true)?,
            break_even_enabled: get_bool("BREAK_EVEN_ENABLED", true)?,
            partial_tp_enabled: get_bool("PARTIAL_TP_ENABLED", false)?,
            break_even_trigger_r: get_f64("BREAK_EVEN_TRIGGER_R", profile.break_even_trigger_r)?,
            trailing_start_r: get_f64("TRAILING_START_R", profile.trailing_start_r)?,
            trailing_atr_multiplier: get_f64(
                "TRAILING_ATR_MULTIPLIER",
                profile.trailing_atr_multiplier,
            )?,
            stop_trigger_method: get_str("STOP_TRIGGER_METHOD", Some("mark_price"))?,
            default_order_type: get_str("DEFAULT_ORDER_TYPE", Some("market_order"))?,
            order_timeout_seconds: get_u64("ORDER_TIMEOUT_SECONDS", 15)?,
            request_timeout_seconds: get_u64("REQUEST_TIMEOUT_SECONDS", 10)?,
            market_data_stale_seconds: get_u64("MARKET_DATA_STALE_SECONDS", 120)?,
            estimated_slippage_bps: get_f64("ESTIMATED_SLIPPAGE_BPS", 5.0)?,
            taker_fee_rate: get_f64("TAKER_FEE_RATE", 0.0005)?,
            maker_fee_rate: get_f64("MAKER_FEE_RATE", 0.0002)?,
            funding_rate_bps: get_f64("FUNDING_RATE_BPS", 1.0)?,
            python_grpc_host: get_str("PYTHON_GRPC_HOST", Some("127.0.0.1"))?,
            python_grpc_port: get_u64("PYTHON_GRPC_PORT", 50051)? as u16,
            grpc_timeout_seconds: get_u64("GRPC_TIMEOUT_SECONDS", 10)?,
            backtest_candles: get_u64("BACKTEST_CANDLES", 1000)? as usize,
            backtest_train_ratio: get_f64("BACKTEST_TRAIN_RATIO", 0.7)?,
            backtest_initial_capital: get_f64("BACKTEST_INITIAL_CAPITAL", 1000.0)?,
            log_level: get_str("LOG_LEVEL", Some("info"))?,
            log_dir: PathBuf::from(get_str("LOG_DIR", Some("logs"))?),
            database_url: get_str("DATABASE_URL", Some("sqlite://data/trading.db"))?,
        };

        cfg.validate()?;
        Ok(cfg)
    }

    /// Primary execution timeframe (prefers 5m if configured, otherwise lowest configured timeframe >= 5m, or first).
    pub fn primary_execution_timeframe(&self) -> Timeframe {
        if self.trading_timeframes.contains(&Timeframe::M5) {
            return Timeframe::M5;
        }
        self.trading_timeframes
            .iter()
            .copied()
            .filter(|tf| *tf != Timeframe::M1)
            .min()
            .unwrap_or(self.trading_timeframes[0])
    }

    /// Sole entry trigger timeframe: prefers 5m (1h=trend, 15m=regime, 5m=entry trigger, 1m=refinement).
    pub fn signal_execution_timeframes(&self) -> Vec<Timeframe> {
        vec![self.primary_execution_timeframe()]
    }

    /// All timeframes to seed and stream via WebSocket (configured TFs + 15m + 1h, plus 4h when 1h/4h active).
    pub fn all_required_timeframes(&self) -> Vec<Timeframe> {
        let mut set = BTreeSet::new();
        for &tf in &self.trading_timeframes {
            set.insert(tf);
        }
        set.insert(Timeframe::M15);
        set.insert(Timeframe::H1);
        if self.trading_timeframes.contains(&Timeframe::H1)
            || self.trading_timeframes.contains(&Timeframe::H4)
        {
            set.insert(Timeframe::H4);
        }
        set.into_iter().collect()
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        Url::parse(&self.delta_base_url).map_err(|e| ConfigError::InvalidValue {
            key: "DELTA_BASE_URL".into(),
            message: format!("invalid URL: {e}"),
        })?;

        Url::parse(&self.delta_public_ws_url).map_err(|e| ConfigError::InvalidValue {
            key: "DELTA_PUBLIC_WS_URL".into(),
            message: format!("invalid public WS URL: {e}"),
        })?;

        Url::parse(&self.delta_ws_url).map_err(|e| ConfigError::InvalidValue {
            key: "DELTA_WS_URL".into(),
            message: format!("invalid WS URL: {e}"),
        })?;

        if self.trading_symbols.is_empty() {
            return Err(ConfigError::InvalidValue {
                key: "TRADING_SYMBOLS".into(),
                message: "at least one trading symbol must be configured".into(),
            });
        }

        if self.trading_timeframes.is_empty() {
            return Err(ConfigError::InvalidValue {
                key: "TRADING_TIMEFRAME".into(),
                message: "at least one valid timeframe must be configured".into(),
            });
        }

        if self.trading_mode != TradingMode::Backtest
            && (self.delta_api_key.is_empty() || self.delta_api_secret.is_empty())
        {
            return Err(ConfigError::SafetyViolation(
                "DELTA_API_KEY and DELTA_API_SECRET must be configured in .env for PAPER and LIVE modes"
                    .into(),
            ));
        }

        if self.trading_mode == TradingMode::Live {
            if !self.enable_live_trading {
                return Err(ConfigError::SafetyViolation(
                    "TRADING_MODE=live requires ENABLE_LIVE_TRADING=true".into(),
                ));
            }
            if !self.stop_loss_enabled
                || !self.take_profit_enabled
                || !self.enable_emergency_kill_switch
            {
                return Err(ConfigError::SafetyViolation(
                    "STOP_LOSS_ENABLED, TAKE_PROFIT_ENABLED, and ENABLE_EMERGENCY_KILL_SWITCH cannot be disabled in LIVE mode".into(),
                ));
            }
            if !self.auto_fetch_balance {
                return Err(ConfigError::SafetyViolation(
                    "AUTO_FETCH_BALANCE cannot be disabled in LIVE mode".into(),
                ));
            }
        }

        if self.risk_per_trade_pct <= 0.0 || self.risk_per_trade_pct > 5.0 {
            return Err(ConfigError::InvalidValue {
                key: "RISK_PER_TRADE".into(),
                message: "must be in (0.0, 5.0] percent".into(),
            });
        }

        if self.max_capital_utilization_pct <= 0.0 || self.max_capital_utilization_pct > 100.0 {
            return Err(ConfigError::InvalidValue {
                key: "MAX_CAPITAL_UTILIZATION".into(),
                message: "must be in (0.0, 100.0]".into(),
            });
        }

        if self.reserve_balance_pct < 0.0 || self.reserve_balance_pct >= 100.0 {
            return Err(ConfigError::InvalidValue {
                key: "RESERVE_BALANCE_PERCENT".into(),
                message: "must be in [0.0, 100.0)".into(),
            });
        }

        if self.max_capital_utilization_pct + self.reserve_balance_pct > 100.0 {
            return Err(ConfigError::InvalidValue {
                key: "MAX_CAPITAL_UTILIZATION + RESERVE_BALANCE_PERCENT".into(),
                message: "combined utilization and reserve percentages cannot exceed 100%".into(),
            });
        }

        if self.max_daily_loss_pct <= 0.0 || self.max_daily_loss_pct > 25.0 {
            return Err(ConfigError::InvalidValue {
                key: "MAX_DAILY_LOSS".into(),
                message: "must be in (0.0, 25.0] percent".into(),
            });
        }

        if self.max_open_positions == 0 {
            return Err(ConfigError::InvalidValue {
                key: "MAX_OPEN_POSITIONS".into(),
                message: "must be >= 1".into(),
            });
        }

        if self.max_leverage == 0 || self.max_leverage > 50 {
            return Err(ConfigError::InvalidValue {
                key: "MAX_LEVERAGE".into(),
                message: "must be in [1, 50]".into(),
            });
        }

        if self.min_signal_confirmations < 1 || self.min_signal_confirmations > 5 {
            return Err(ConfigError::InvalidValue {
                key: "MIN_SIGNAL_CONFIRMATIONS".into(),
                message: "must be in [1, 5]".into(),
            });
        }

        if self.min_adx < 0.0 || self.min_adx > 60.0 {
            return Err(ConfigError::InvalidValue {
                key: "MIN_ADX".into(),
                message: "must be in [0.0, 60.0]".into(),
            });
        }

        if self.balance_refresh_seconds == 0 {
            return Err(ConfigError::InvalidValue {
                key: "BALANCE_REFRESH_SECONDS".into(),
                message: "must be >= 1".into(),
            });
        }

        if self.balance_stale_seconds < self.balance_refresh_seconds {
            return Err(ConfigError::InvalidValue {
                key: "BALANCE_STALE_SECONDS".into(),
                message: "must be >= BALANCE_REFRESH_SECONDS".into(),
            });
        }

        if self.candle_history_limit < 60 {
            return Err(ConfigError::InvalidValue {
                key: "CANDLE_HISTORY_LIMIT".into(),
                message: "must be >= 60 for EMA50/MACD/ATR warm-up".into(),
            });
        }

        if !matches!(
            self.default_order_type.as_str(),
            "market_order" | "limit_order"
        ) {
            return Err(ConfigError::InvalidValue {
                key: "DEFAULT_ORDER_TYPE".into(),
                message: "must be market_order or limit_order".into(),
            });
        }

        if !matches!(
            self.stop_trigger_method.as_str(),
            "mark_price" | "last_traded_price" | "spot_price"
        ) {
            return Err(ConfigError::InvalidValue {
                key: "STOP_TRIGGER_METHOD".into(),
                message: "must be mark_price, last_traded_price, or spot_price".into(),
            });
        }

        if self.backtest_train_ratio <= 0.1 || self.backtest_train_ratio >= 0.95 {
            return Err(ConfigError::InvalidValue {
                key: "BACKTEST_TRAIN_RATIO".into(),
                message: "must be between 0.1 and 0.95".into(),
            });
        }

        Ok(())
    }

    pub fn grpc_endpoint(&self) -> String {
        format!("http://{}:{}", self.python_grpc_host, self.python_grpc_port)
    }

    pub fn effective_min_net_risk_reward(&self) -> f64 {
        let base_raw = self.algo_mode.defaults().min_risk_reward.max(1e-9);
        (self.algo_mode.min_net_risk_reward() * (self.min_risk_reward / base_raw)).max(0.50)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_algo_mode_low_medium_high_presets() {
        let base = |mode: &str| {
            let mut m = HashMap::new();
            m.insert("DELTA_API_KEY", "k".to_string());
            m.insert("DELTA_API_SECRET", "s".to_string());
            m.insert("ALGO_MODE", mode.to_string());
            m.insert("RISK_PER_TRADE", "".to_string());
            m.insert("MAX_LEVERAGE", "".to_string());
            AppConfig::from_lookup(|k| m.get(k).cloned()).unwrap()
        };

        let low = base("low");
        assert_eq!(low.algo_mode, AlgoMode::Low);
        assert_eq!(low.risk_per_trade_pct, 0.25);
        assert_eq!(low.reserve_balance_pct, 65.0);
        assert_eq!(low.max_open_positions, 6);
        assert_eq!(low.max_correlated_positions, 4);
        assert_eq!(low.max_portfolio_risk_pct, 1.5);
        assert_eq!(low.min_signal_confirmations, 4);
        assert_eq!(low.min_adx, 16.0);
        assert_eq!(low.cooldown_candles, 2);
        assert_eq!(low.atr_sl_multiplier, 1.5);
        assert_eq!(low.atr_tp_multiplier, 3.0);

        let med = base("medium");
        assert_eq!(med.algo_mode, AlgoMode::Medium);
        assert_eq!(med.risk_per_trade_pct, 0.5);
        assert_eq!(med.reserve_balance_pct, 50.0);
        assert_eq!(med.max_open_positions, 8);
        assert_eq!(med.max_correlated_positions, 5);
        assert_eq!(med.max_portfolio_risk_pct, 4.0);
        assert_eq!(med.min_signal_confirmations, 4);
        assert_eq!(med.min_adx, 16.0);
        assert_eq!(med.cooldown_candles, 1);
        assert_eq!(med.atr_sl_multiplier, 1.4);
        assert_eq!(med.atr_tp_multiplier, 2.8);

        let high = base("high");
        assert_eq!(high.algo_mode, AlgoMode::High);
        assert_eq!(high.risk_per_trade_pct, 0.75);
        assert_eq!(high.reserve_balance_pct, 35.0);
        assert_eq!(high.max_capital_utilization_pct, 35.0);
        assert_eq!(high.max_open_positions, 11);
        assert_eq!(high.max_correlated_positions, 7);
        assert_eq!(high.max_portfolio_risk_pct, 8.5);
        assert_eq!(high.max_leverage, 2);
        assert_eq!(high.min_signal_confirmations, 4);
        assert_eq!(high.min_adx, 16.0);
        assert_eq!(high.atr_sl_multiplier, 1.4);
        assert_eq!(high.atr_tp_multiplier, 2.8);

        let max_high = base("max_high");
        assert_eq!(max_high.algo_mode, AlgoMode::MaxHigh);
        assert_eq!(max_high.risk_per_trade_pct, 1.0);
        assert_eq!(max_high.reserve_balance_pct, 45.0);
        assert_eq!(max_high.max_capital_utilization_pct, 45.0);
        assert_eq!(max_high.max_open_positions, 15);
        assert_eq!(max_high.max_correlated_positions, 10);
        assert_eq!(max_high.max_portfolio_risk_pct, 15.0);
        assert_eq!(max_high.max_leverage, 2);
        assert_eq!(max_high.min_signal_confirmations, 4);
        assert_eq!(max_high.min_adx, 14.0);
        assert_eq!(max_high.atr_sl_multiplier, 1.4);
        assert_eq!(max_high.atr_tp_multiplier, 2.8);
        assert!(max_high.require_primary_trend);

        let ultra = base("ultra_high");
        assert_eq!(ultra.algo_mode, AlgoMode::UltraHigh);
        assert_eq!(ultra.risk_per_trade_pct, 0.50);
        assert_eq!(ultra.min_signal_confirmations, 4);
        assert_eq!(ultra.min_adx, 12.0);
        assert_eq!(ultra.atr_sl_multiplier, 1.3);
        assert_eq!(ultra.atr_tp_multiplier, 2.1);
        assert_eq!(ultra.min_risk_reward, 1.4);
        assert!(ultra.require_primary_trend);

        let auto_sel = base("auto_select");
        assert_eq!(auto_sel.algo_mode, AlgoMode::AutoSelect);
        assert_eq!(auto_sel.risk_per_trade_pct, 1.0);
        assert_eq!(auto_sel.atr_sl_multiplier, 1.4);
        assert_eq!(auto_sel.atr_tp_multiplier, 2.8);
        assert_eq!(auto_sel.min_risk_reward, 1.35);
    }

    #[test]
    fn test_multi_timeframe_parsing() {
        let mut m = HashMap::new();
        m.insert("DELTA_API_KEY", "k".to_string());
        m.insert("DELTA_API_SECRET", "s".to_string());
        m.insert("TRADING_TIMEFRAME", "1m, 5m, 15m, 1h, 5m".to_string());
        let cfg = AppConfig::from_lookup(|k| m.get(k).cloned()).unwrap();
        assert_eq!(
            cfg.trading_timeframes,
            vec![Timeframe::M1, Timeframe::M5, Timeframe::M15, Timeframe::H1]
        );
        assert_eq!(cfg.primary_execution_timeframe(), Timeframe::M5);
        assert_eq!(cfg.signal_execution_timeframes(), vec![Timeframe::M5]);
    }

    #[test]
    fn test_explicit_override_on_top_of_algo_mode() {
        let mut m = HashMap::new();
        m.insert("DELTA_API_KEY", "k".to_string());
        m.insert("DELTA_API_SECRET", "s".to_string());
        m.insert("ALGO_MODE", "high".to_string());
        m.insert("RISK_PER_TRADE", "0.60".to_string());
        let cfg = AppConfig::from_lookup(|k| m.get(k).cloned()).unwrap();
        assert_eq!(cfg.algo_mode, AlgoMode::High);
        assert_eq!(cfg.risk_per_trade_pct, 0.60);
        assert_eq!(cfg.max_leverage, 2);
    }
}
