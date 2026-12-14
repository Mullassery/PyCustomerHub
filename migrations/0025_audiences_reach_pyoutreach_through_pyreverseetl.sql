-- Audience changes reach PyOutreach only through PyReverseETL, which reads the
-- pyoutreach_audience_changes view. The worker's direct notices keep events,
-- merges and erasures.
DROP TRIGGER outreach_membership ON audience_membership_events;
DROP FUNCTION outreach_on_membership();

-- Notices already queued would repeat what PyReverseETL sends.
DELETE FROM outreach_outbox WHERE message->>'type' IN ('audience.entered', 'audience.exited');
