-- The health field RB-004 reads (API-025 `ack_p95_ms`): the 95th percentile
-- of the last hour's first-try injections. Without this it reads the whole of
-- deliveries, which keeps what was never handed to a session that is gone.
CREATE INDEX deliveries_acked ON deliveries (delivered_at) WHERE via = 'inject' AND attempts = 1;
