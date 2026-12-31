use std::{
    borrow::Cow,
    sync::{Arc, OnceLock},
    time::Duration,
};

use crate::{
    Channel as RevoltChannel,
    events::{client::EventV1, rabbit::*},
};
use crate::{Message, SystemNotice, User};
use lapin::{
    BasicProperties, Channel, Connection, ConnectionProperties, Error as AMQPError, ExchangeKind,
    options::{BasicPublishOptions, ExchangeDeclareOptions},
    protocol::basic::AMQPProperties,
    types::{AMQPValue, FieldTable},
};
use revolt_config::config;
use revolt_models::v0::{AccountEvent, PushNotification};
use revolt_result::Result;

use serde_json::to_string;

static AMQP_INSTANCE: OnceLock<AMQP> = OnceLock::new();

pub fn get_amqp() -> &'static AMQP {
    AMQP_INSTANCE.get().expect("No AMQP instance set.")
}

/// How long to wait for the first connection before giving up, retries would otherwise hang startup forever
pub const AMQP_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Reconnect automatically, otherwise a RabbitMQ restart leaves us dead until we restart too
pub fn amqp_connection_properties() -> ConnectionProperties {
    ConnectionProperties::default()
        .configure_backoff(|backoff| {
            backoff
                .with_max_delay(Duration::from_secs(30))
                .without_max_times()
        })
        .enable_auto_recover()
}

/// Publish an account lifecycle event without failing the caller.
///
/// Worst case, this gets reconciled, so all we need to do is log for our
/// information but not necessarily fail the operation.
pub async fn publish_account_event(event: AccountEvent) {
    if let Err(error) = get_amqp().account_event(&event).await {
        log::error!(
            "Failed to publish {} for {}: {error:?}",
            event.routing_key(),
            event.user_id()
        );
    }
}

#[derive(Clone)]
pub struct AMQP {
    friend_request_accepted: Arc<Channel>,
    friend_request_received: Arc<Channel>,
    generic_message: Arc<Channel>,
    message_sent: Arc<Channel>,
    mass_mention_message_sent: Arc<Channel>,
    ack_notification_message: Arc<Channel>,
    dm_call_updated: Arc<Channel>,
    system_notice: Arc<Channel>,
    process_ack: Arc<Channel>,
    publish_event: Arc<Channel>,
    account_event: Arc<Channel>,
    #[allow(unused)]
    connection: Arc<Connection>,
}

impl AMQP {
    pub async fn new(connection: Arc<Connection>) -> Self {
        let this = Self {
            friend_request_accepted: Self::create_channel(&connection).await,
            friend_request_received: Self::create_channel(&connection).await,
            generic_message: Self::create_channel(&connection).await,
            message_sent: Self::create_channel(&connection).await,
            mass_mention_message_sent: Self::create_channel(&connection).await,
            ack_notification_message: Self::create_channel(&connection).await,
            dm_call_updated: Self::create_channel(&connection).await,
            system_notice: Self::create_channel(&connection).await,
            process_ack: Self::create_channel(&connection).await,
            publish_event: Self::create_channel(&connection).await,
            account_event: Self::create_channel(&connection).await,
            connection,
        };

        // Publishing to a missing exchange closes the channel, so make sure
        // the account events exchange exists before anything is sent to it
        let config = config().await;
        if let Some(exchange) = &config.api.entitlements.account_events_exchange {
            this.account_event
                .exchange_declare(
                    exchange.clone().into(),
                    ExchangeKind::Topic,
                    ExchangeDeclareOptions {
                        durable: true,
                        ..Default::default()
                    },
                    FieldTable::default(),
                )
                .await
                .expect("Failed to declare account events exchange");
        }

        let _ = AMQP_INSTANCE.set(this.clone());

        this
    }

    pub async fn new_auto() -> Self {
        let config = revolt_config::config().await;

        let connection = Arc::new(
            tokio::time::timeout(
                AMQP_CONNECT_TIMEOUT,
                Connection::connect(
                    &format!(
                        "amqp://{}:{}@{}:{}",
                        &config.rabbit.username,
                        &config.rabbit.password,
                        &config.rabbit.host,
                        &config.rabbit.port,
                    ),
                    amqp_connection_properties(),
                ),
            )
            .await
            .expect("Timed out connecting to RabbitMQ")
            .expect("Failed to connect to RabbitMQ"),
        );

        Self::new(connection).await
    }

    async fn create_channel(connection: &Connection) -> Arc<Channel> {
        Arc::new(
            connection
                .create_channel()
                .await
                .expect("Failed to create channel"),
        )
    }

    pub fn connection(&self) -> &Arc<Connection> {
        &self.connection
    }

    pub async fn friend_request_accepted(
        &self,
        accepted_request_user: &User,
        sent_request_user: &User,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;
        let payload = FRAcceptedPayload {
            accepted_user: accepted_request_user.to_owned(),
            user: sent_request_user.id.clone(),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending friend request accept payload on channel {}: {}",
            config.pushd.get_fr_accepted_routing_key(),
            payload
        );

        self.friend_request_accepted
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_fr_accepted_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn friend_request_received(
        &self,
        received_request_user: &User,
        sent_request_user: &User,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;
        let payload = FRReceivedPayload {
            from_user: sent_request_user.to_owned(),
            user: received_request_user.id.clone(),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending friend request received payload on channel {}: {}",
            config.pushd.get_fr_received_routing_key(),
            payload
        );

        self.friend_request_received
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_fr_received_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn generic_message(
        &self,
        user: &User,
        title: String,
        body: String,
        icon: Option<String>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;
        let payload = GenericPayload {
            title,
            body,
            icon,
            user: user.to_owned(),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending generic payload on channel {}: {}",
            config.pushd.get_generic_routing_key(),
            payload
        );

        self.generic_message
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_generic_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn message_sent(
        &self,
        message: &Message,
        channel: &RevoltChannel,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = MessageSentPayload {
            message: Cow::Borrowed(message),
            channel: Cow::Borrowed(channel),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending message payload on channel {}: {}",
            config.pushd.get_message_routing_key(),
            payload
        );

        self.message_sent
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_message_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn mass_mention_message_sent(
        &self,
        server_id: String,
        payload: Vec<PushNotification>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = MassMessageSentPayload {
            notifications: payload,
            server_id,
        };
        let payload = to_string(&payload).unwrap();

        let routing_key = config.pushd.get_mass_mention_routing_key();

        debug!(
            "Sending mass mention payload on channel {}: {}",
            routing_key, payload
        );

        self.mass_mention_message_sent
            .basic_publish(
                config.pushd.exchange.clone().into(),
                routing_key.into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # Sends an ack to pushd to update badges on iPhones.
    /// Not to be confused with the process_ack function, which handles sending all acks to crond for processing.
    pub async fn ack_notification_message(
        &self,
        user_id: String,
        channel_id: String,
        message_id: String,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = AckPayload {
            user_id: user_id.clone(),
            channel_id: channel_id.clone(),
            message_id,
        };
        let payload = to_string(&payload).unwrap();

        info!(
            "Sending ack payload on channel {}: {}",
            config.pushd.ack_queue, payload
        );

        let mut headers = FieldTable::default();
        headers.insert(
            "x-deduplication-header".into(),
            AMQPValue::LongString(format!("{}-{}", &user_id, &channel_id).into()),
        );

        self.ack_notification_message
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.ack_queue.into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # DM Call Update
    /// Used to send an update about a DM call, eg. start or end of a call.
    /// Recipients can be used to narrow the scope of recipients, otherwise all recipients will be notified.
    /// `ended` refers to the ringing period, not necessarily the call itself.
    pub async fn dm_call_updated(
        &self,
        initiator_id: &str,
        channel_id: &str,
        started_at: Option<&str>,
        ended: bool,
        recipients: Option<Vec<String>>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = InternalDmCallPayload {
            payload: DmCallPayload {
                initiator_id: initiator_id.to_string(),
                channel_id: channel_id.to_string(),
                started_at: started_at.map(|f| f.to_string()),
                ended,
            },
            recipients,
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending dm call update payload on channel {}: {}",
            config.pushd.get_dm_call_routing_key(),
            payload
        );

        self.dm_call_updated
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_dm_call_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # System Notice
    /// Used to send a push notification for a notice from the system account
    pub async fn system_notice(
        &self,
        user_id: &str,
        notice: SystemNotice,
        message: Option<SystemNoticeMessage>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = SystemNoticePayload {
            notice,
            message,
            user: user_id.to_string(),
        };
        let payload = to_string(&payload).unwrap();

        debug!(
            "Sending system notice payload on channel {}: {}",
            config.pushd.get_system_notice_routing_key(),
            payload
        );

        self.system_notice
            .basic_publish(
                config.pushd.exchange.clone().into(),
                config.pushd.get_system_notice_routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// # Send an ack to crond for processing
    pub async fn process_ack(
        &self,
        user_id: &str,
        channel_id: Option<&str>,
        server_id: Option<&str>,
    ) -> Result<(), AMQPError> {
        let config = revolt_config::config().await;

        let payload = AckEventPayload {
            user_id: user_id.to_string(),
            channel_id: channel_id.map(|value| value.to_string()),
            server_id: server_id.map(|value| value.to_string()),
        };
        let payload = to_string(&payload).unwrap();

        info!(
            "Sending ack processor event on exchange {}, channel {}: {}",
            config.rabbit.default_exchange, config.rabbit.queues.acks, payload
        );

        self.process_ack
            .basic_publish(
                config.rabbit.default_exchange.clone().into(),
                config.rabbit.queues.acks.into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    /// Publish an account lifecycle event, iff exchange is configured
    pub async fn account_event(&self, event: &AccountEvent) -> Result<(), AMQPError> {
        let config = config().await;
        let Some(exchange) = &config.api.entitlements.account_events_exchange else {
            return Ok(());
        };

        let payload = to_string(event).unwrap();
        debug!(
            "Sending account event on exchange {exchange}, routing key {}: {payload}",
            event.routing_key()
        );

        self.account_event
            .basic_publish(
                exchange.clone().into(),
                event.routing_key().into(),
                BasicPublishOptions::default(),
                payload.as_bytes(),
                AMQPProperties::default()
                    .with_content_type("application/json".into())
                    .with_delivery_mode(2),
            )
            .await?;

        Ok(())
    }

    pub async fn publish_event(&self, channel: String, event: &EventV1) -> Result<(), AMQPError> {
        let mut headers = FieldTable::default();
        headers.insert("c".into(), AMQPValue::LongString(channel.into()));

        let config = config().await;

        self.publish_event
            .basic_publish(
                config.rabbit.default_exchange.clone().into(),
                config.rabbit.queues.events.into(),
                BasicPublishOptions::default(),
                &erltf_serde::to_bytes(event).unwrap(),
                BasicProperties::default().with_headers(headers),
            )
            .await?;

        Ok(())
    }

    pub async fn publish_event_broadcast(
        &self,
        channels: Vec<String>,
        event: &EventV1,
    ) -> Result<(), AMQPError> {
        let mut headers = FieldTable::default();
        headers.insert(
            "c".into(),
            AMQPValue::FieldArray(
                channels
                    .into_iter()
                    .map(|c| AMQPValue::LongString(c.into()))
                    .collect::<Vec<_>>()
                    .into(),
            ),
        );

        let config = config().await;

        self.publish_event
            .basic_publish(
                config.rabbit.default_exchange.clone().into(),
                config.rabbit.queues.events.into(),
                BasicPublishOptions::default(),
                &erltf_serde::to_bytes(event).unwrap(),
                BasicProperties::default().with_headers(headers),
            )
            .await?;

        Ok(())
    }
}
