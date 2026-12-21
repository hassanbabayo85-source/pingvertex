-- Enforce the one-to-one relationship between a monitor and its API flow.
--
-- Application-level duplicate detection can race when concurrent requests
-- both observe that no flow exists for the same monitor.
--
-- PostgreSQL enforces this invariant for every insertion path.
--
-- Existing duplicate records require explicit operator review.
-- This migration never deletes or merges existing API flows.

DO $$
DECLARE
    duplicate_groups BIGINT;
BEGIN
    SELECT COUNT(*)
    INTO duplicate_groups
    FROM (
        SELECT monitor_id
        FROM api_flows
        GROUP BY monitor_id
        HAVING COUNT(*) > 1
    ) AS duplicates;

    IF duplicate_groups > 0 THEN
        RAISE EXCEPTION
            'Migration 0136 cannot enforce API flow uniqueness. Found % monitor(s) with multiple API flows.',
            duplicate_groups
            USING HINT = 'Review duplicate API flows and resolve them before retrying the migration.';
    END IF;
END
$$;

ALTER TABLE api_flows
    ADD CONSTRAINT uq_api_flows_monitor_id
    UNIQUE (monitor_id);
