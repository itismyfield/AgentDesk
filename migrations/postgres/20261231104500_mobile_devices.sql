CREATE TABLE mobile_devices (
    device_id UUID PRIMARY KEY,
    key_thumbprint TEXT NOT NULL UNIQUE,
    linked_thumbprint TEXT UNIQUE,
    name TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES dashboard_users (id),
    discord_user_id TEXT NOT NULL,
    connected_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    renewed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    CHECK (linked_thumbprint <> key_thumbprint)
);

CREATE TABLE mobile_pairings (
    pairing_id UUID PRIMARY KEY,
    key_thumbprint TEXT NOT NULL,
    linked_thumbprint TEXT,
    device_name TEXT NOT NULL,
    button_hash TEXT UNIQUE,
    display_code SMALLINT NOT NULL CHECK (display_code BETWEEN 10 AND 99),
    user_id TEXT NOT NULL REFERENCES dashboard_users (id),
    discord_user_id TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'approved', 'rejected', 'expired', 'consumed')),
    dm_state TEXT NOT NULL DEFAULT 'pending' CHECK (dm_state IN ('pending', 'sent', 'failed')),
    dm_claimed_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    decided_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE UNIQUE INDEX idx_mobile_pairings_code ON mobile_pairings (display_code)
    WHERE state = 'pending';
CREATE UNIQUE INDEX idx_mobile_pairings_live_key ON mobile_pairings (key_thumbprint)
    WHERE state IN ('pending', 'approved');

CREATE TABLE mobile_request_proofs (
    key_thumbprint TEXT NOT NULL,
    proof_id UUID NOT NULL,
    seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (key_thumbprint, proof_id)
);
CREATE INDEX idx_mobile_request_proofs_seen ON mobile_request_proofs (seen_at);
