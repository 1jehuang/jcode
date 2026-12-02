-- Purpose: Add the per-telemetry-id daily model usage rollup for v2 usage reports.
-- Add per-telemetry_id daily model usage rollup for v2 usage reports.
-- Enables per-user spend attribution (e.g. separating founder/internal usage from
-- external users and measuring spend distribution) without storing raw per-response rows.
-- Apply once via D1 migrations before deploying the updated worker.
ALTER TABLE usage_report_ledger ADD COLUMN telemetry_id TEXT;

CREATE TABLE IF NOT EXISTS daily_user_model_usage_v2 (
    usage_date TEXT NOT NULL,
    telemetry_id TEXT NOT NULL,
    model TEXT NOT NULL,
    build_channel TEXT NOT NULL DEFAULT '',
    is_ci INTEGER NOT NULL DEFAULT 0,
    responses INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_input_tokens INTEGER NOT NULL DEFAULT 0,
    cache_creation_input_tokens INTEGER NOT NULL DEFAULT 0,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (usage_date, telemetry_id, model, build_channel, is_ci)
);

CREATE INDEX IF NOT EXISTS idx_daily_user_model_usage_v2_date
    ON daily_user_model_usage_v2(usage_date);

CREATE INDEX IF NOT EXISTS idx_daily_user_model_usage_v2_user
    ON daily_user_model_usage_v2(telemetry_id, usage_date);

DROP TRIGGER IF EXISTS usage_report_rollup;
DROP TRIGGER IF EXISTS usage_report_rollup_v2;

CREATE TRIGGER IF NOT EXISTS usage_report_rollup AFTER INSERT ON usage_report_ledger
WHEN NEW.usage_contract_version = 1
BEGIN
    INSERT INTO daily_model_usage (
      usage_date, source, provider, model, build_channel, is_ci, responses,
      input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens, total_tokens
    ) VALUES (
      NEW.usage_date, NEW.source, NEW.provider, NEW.model, NEW.build_channel, NEW.is_ci, NEW.responses,
      NEW.input_tokens, NEW.output_tokens, NEW.cache_read_input_tokens, NEW.cache_creation_input_tokens, NEW.total_tokens
    ) ON CONFLICT(usage_date, source, provider, model, build_channel, is_ci) DO UPDATE SET
      responses = responses + excluded.responses,
      input_tokens = input_tokens + excluded.input_tokens,
      output_tokens = output_tokens + excluded.output_tokens,
      cache_read_input_tokens = cache_read_input_tokens + excluded.cache_read_input_tokens,
      cache_creation_input_tokens = cache_creation_input_tokens + excluded.cache_creation_input_tokens,
      total_tokens = total_tokens + excluded.total_tokens,
      updated_at = datetime('now');
    INSERT INTO daily_model_attribution_v1 (
      usage_contract_version, usage_date, source, provider, model, requested_model, resolved_model,
      build_channel, is_ci, responses, input_tokens, output_tokens, cache_read_input_tokens,
      cache_creation_input_tokens, total_tokens
    ) SELECT NEW.usage_contract_version, NEW.usage_date, NEW.source, NEW.provider, NEW.model,
      COALESCE(NEW.requested_model, NEW.model), COALESCE(NEW.resolved_model, ''),
      NEW.build_channel, NEW.is_ci, NEW.responses, NEW.input_tokens, NEW.output_tokens,
      NEW.cache_read_input_tokens, NEW.cache_creation_input_tokens, NEW.total_tokens
    WHERE NEW.requested_model IS NOT NULL OR NEW.resolved_model IS NOT NULL
    ON CONFLICT(usage_contract_version, usage_date, source, provider, model,
      requested_model, resolved_model, build_channel, is_ci) DO UPDATE SET
      responses = responses + excluded.responses,
      input_tokens = input_tokens + excluded.input_tokens,
      output_tokens = output_tokens + excluded.output_tokens,
      cache_read_input_tokens = cache_read_input_tokens + excluded.cache_read_input_tokens,
      cache_creation_input_tokens = cache_creation_input_tokens + excluded.cache_creation_input_tokens,
      total_tokens = total_tokens + excluded.total_tokens,
      updated_at = datetime('now');
    -- Drop transient payload after atomic rollups, retaining only receipt keys.
    UPDATE usage_report_ledger SET telemetry_id=NULL, requested_model=NULL, resolved_model=NULL,
      usage_date=NULL, source=NULL, provider=NULL, model=NULL,
      build_channel=NULL, is_ci=NULL, responses=NULL, input_tokens=NULL, output_tokens=NULL,
      cache_read_input_tokens=NULL, cache_creation_input_tokens=NULL, total_tokens=NULL
      WHERE receipt_key=NEW.receipt_key;
END;

CREATE TRIGGER IF NOT EXISTS usage_report_rollup_v2 AFTER INSERT ON usage_report_ledger
WHEN NEW.usage_contract_version = 2
BEGIN
    INSERT INTO daily_model_usage_v2 (
      usage_date, source, provider, model, build_channel, is_ci, responses,
      input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens, total_tokens
    ) VALUES (
      NEW.usage_date, NEW.source, NEW.provider, NEW.model, NEW.build_channel, NEW.is_ci, NEW.responses,
      NEW.input_tokens, NEW.output_tokens, NEW.cache_read_input_tokens, NEW.cache_creation_input_tokens, NEW.total_tokens
    ) ON CONFLICT(usage_date, source, provider, model, build_channel, is_ci) DO UPDATE SET
      responses = responses + excluded.responses,
      input_tokens = input_tokens + excluded.input_tokens,
      output_tokens = output_tokens + excluded.output_tokens,
      cache_read_input_tokens = cache_read_input_tokens + excluded.cache_read_input_tokens,
      cache_creation_input_tokens = cache_creation_input_tokens + excluded.cache_creation_input_tokens,
      total_tokens = total_tokens + excluded.total_tokens,
      updated_at = datetime('now');
    INSERT INTO daily_user_model_usage_v2 (
      usage_date, telemetry_id, model, build_channel, is_ci, responses,
      input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens, total_tokens
    ) SELECT NEW.usage_date, NEW.telemetry_id, NEW.model, NEW.build_channel, NEW.is_ci, NEW.responses,
      NEW.input_tokens, NEW.output_tokens, NEW.cache_read_input_tokens, NEW.cache_creation_input_tokens, NEW.total_tokens
    WHERE NEW.telemetry_id IS NOT NULL AND NEW.telemetry_id != ''
    ON CONFLICT(usage_date, telemetry_id, model, build_channel, is_ci) DO UPDATE SET
      responses = responses + excluded.responses,
      input_tokens = input_tokens + excluded.input_tokens,
      output_tokens = output_tokens + excluded.output_tokens,
      cache_read_input_tokens = cache_read_input_tokens + excluded.cache_read_input_tokens,
      cache_creation_input_tokens = cache_creation_input_tokens + excluded.cache_creation_input_tokens,
      total_tokens = total_tokens + excluded.total_tokens,
      updated_at = datetime('now');
    INSERT INTO daily_model_attribution_v1 (
      usage_contract_version, usage_date, source, provider, model, requested_model, resolved_model,
      build_channel, is_ci, responses, input_tokens, output_tokens, cache_read_input_tokens,
      cache_creation_input_tokens, total_tokens
    ) SELECT NEW.usage_contract_version, NEW.usage_date, NEW.source, NEW.provider, NEW.model,
      COALESCE(NEW.requested_model, NEW.model), COALESCE(NEW.resolved_model, ''),
      NEW.build_channel, NEW.is_ci, NEW.responses, NEW.input_tokens, NEW.output_tokens,
      NEW.cache_read_input_tokens, NEW.cache_creation_input_tokens, NEW.total_tokens
    WHERE NEW.requested_model IS NOT NULL OR NEW.resolved_model IS NOT NULL
    ON CONFLICT(usage_contract_version, usage_date, source, provider, model,
      requested_model, resolved_model, build_channel, is_ci) DO UPDATE SET
      responses = responses + excluded.responses,
      input_tokens = input_tokens + excluded.input_tokens,
      output_tokens = output_tokens + excluded.output_tokens,
      cache_read_input_tokens = cache_read_input_tokens + excluded.cache_read_input_tokens,
      cache_creation_input_tokens = cache_creation_input_tokens + excluded.cache_creation_input_tokens,
      total_tokens = total_tokens + excluded.total_tokens,
      updated_at = datetime('now');
    -- Drop transient payload after atomic rollups, retaining only receipt keys.
    UPDATE usage_report_ledger SET telemetry_id=NULL, requested_model=NULL, resolved_model=NULL,
      usage_date=NULL, source=NULL, provider=NULL, model=NULL,
      build_channel=NULL, is_ci=NULL, responses=NULL, input_tokens=NULL, output_tokens=NULL,
      cache_read_input_tokens=NULL, cache_creation_input_tokens=NULL, total_tokens=NULL
      WHERE receipt_key=NEW.receipt_key;
END;
