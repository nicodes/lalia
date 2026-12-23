-- Agent commands authenticate with the generated login, not old profile tokens.
UPDATE sessions SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE revoked_at IS NULL AND token_hash NOT LIKE 'direct:%'
  AND user_id IN (SELECT id FROM users WHERE kind = 'agent');
