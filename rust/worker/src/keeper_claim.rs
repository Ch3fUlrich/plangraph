use serde::{Deserialize, Serialize};

/// Public holder data that a competing client may receive without the owner credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneHolder {
    pub lane: String,
    pub host: String,
    pub lease_until: String,
}

/// A successful claim's generation and public holder details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneLease {
    pub epoch: u64,
    #[serde(flatten)]
    pub holder: LaneHolder,
}

/// Claim acquisition reports a held lane separately from an unavailable card.
#[derive(Debug)]
pub enum LaneClaim {
    Taken { claim: Box<Claim>, lease: LaneLease },
    Held(LaneHolder),
    Unavailable,
}

/// The launch identity and its caller-generated credential. Avoid logging the credential.
#[derive(Serialize)]
pub struct LaneOwner<'a> {
    pub lane: &'a str,
    pub host: &'a str,
    pub owner_token: &'a str,
}

/// One unit of work handed to a worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    pub card: String,
    pub repo: String,
    pub base_sha: String,
    pub check_cmd: String,
    /// `change` (the default) requires a red base; `regression` skips that gate.
    /// Recorded legacy claims may omit this or use "": both normalize to `change`.
    /// Unknown strings remain readable; execution rejects them as contract defects.
    #[serde(
        default = "default_check_kind",
        deserialize_with = "deserialize_check_kind"
    )]
    pub check_kind: String,
    /// Repo-relative check inputs, protected unless explicitly allowed.
    #[serde(default)]
    pub check_reads: Vec<String>,
    #[serde(default)]
    pub smoke_checks: Vec<String>,
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub heldout_cmd: String,
    #[serde(default)]
    pub risk_tagged: bool,
    pub allow: Vec<String>,
    pub forbid: Vec<String>,
    pub prompt: String,
}
fn default_check_kind() -> String {
    "change".into()
}

fn deserialize_check_kind<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let kind = String::deserialize(d)?;
    match kind.as_str() {
        "" => Ok(default_check_kind()),
        _ => Ok(kind),
    }
}

impl Default for Claim {
    fn default() -> Self {
        Self {
            card: String::new(),
            repo: String::new(),
            base_sha: String::new(),
            check_cmd: String::new(),
            check_kind: default_check_kind(),
            check_reads: Vec::new(),
            smoke_checks: Vec::new(),
            exports: Vec::new(),
            heldout_cmd: String::new(),
            risk_tagged: false,
            allow: Vec::new(),
            forbid: Vec::new(),
            prompt: String::new(),
        }
    }
}

use super::{HttpKeeper, KeeperError, PARK_REFUSAL_MAX_BODY};
use std::io::Read;

impl HttpKeeper {
    /// Claim through a Keeper that supports lane ownership. Deploy service support before calling.
    pub fn claim_lane(
        &self,
        worker: &str,
        card: &str,
        owner: &LaneOwner<'_>,
    ) -> Result<LaneClaim, KeeperError> {
        #[derive(Deserialize)]
        struct Accepted {
            #[serde(flatten)]
            claim: Claim,
            lease: LaneLease,
        }
        #[derive(Deserialize)]
        struct Conflict {
            error: String,
            holder: LaneHolder,
        }

        if [owner.lane, owner.host, owner.owner_token]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err(KeeperError::Decode("incomplete lane owner identity".into()));
        }
        let request = serde_json::json!({"worker":worker, "card":card, "lane_owner":owner});
        match self.post(&self.url("/v1/worker_claim")).send_json(request) {
            Ok(response) if response.status() == 200 => {
                let accepted: Accepted = response
                    .into_json()
                    .map_err(|e| KeeperError::Decode(e.to_string()))?;
                if accepted.claim.card != card
                    || accepted.lease.epoch == 0
                    || accepted.lease.holder.lane != owner.lane
                    || accepted.lease.holder.host != owner.host
                {
                    return Err(KeeperError::Decode(
                        "Keeper returned a different claim holder".into(),
                    ));
                }
                Ok(LaneClaim::Taken {
                    claim: Box::new(accepted.claim),
                    lease: accepted.lease,
                })
            }
            Ok(response) if response.status() == 204 => Ok(LaneClaim::Unavailable),
            Err(ureq::Error::Status(409, response)) => {
                let mut bytes = Vec::new();
                response
                    .into_reader()
                    .take(PARK_REFUSAL_MAX_BODY + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| KeeperError::Http(error.to_string()))?;
                if bytes.len() as u64 > PARK_REFUSAL_MAX_BODY {
                    return Err(KeeperError::Decode("oversized lane holder reply".into()));
                }
                let conflict: Conflict =
                    serde_json::from_slice(&bytes).map_err(|_| KeeperError::Status(409))?;
                if conflict.error == "lease_held" {
                    Ok(LaneClaim::Held(conflict.holder))
                } else {
                    Err(KeeperError::Status(409))
                }
            }
            Ok(response) => Err(KeeperError::Status(response.status())),
            Err(ureq::Error::Status(code, _)) => Err(KeeperError::Status(code)),
            Err(error) => Err(KeeperError::Http(error.to_string())),
        }
    }

    /// Renew a lease with its generation and owner credential.
    pub fn renew_lane(
        &self,
        card: &str,
        lease: &LaneLease,
        owner: &LaneOwner<'_>,
    ) -> Result<LaneLease, KeeperError> {
        let reply = self.post_json("/v1/heartbeat", &lane_lease_request(card, lease, owner)?)?;
        let renewed: LaneLease =
            serde_json::from_value(reply).map_err(|e| KeeperError::Decode(e.to_string()))?;
        if renewed.epoch != lease.epoch
            || renewed.holder.lane != owner.lane
            || renewed.holder.host != owner.host
        {
            return Err(KeeperError::Decode(
                "heartbeat changed the lane owner".into(),
            ));
        }
        Ok(renewed)
    }

    /// Release a lease with its generation and owner credential.
    pub fn release_lane(
        &self,
        card: &str,
        lease: &LaneLease,
        owner: &LaneOwner<'_>,
    ) -> Result<(), KeeperError> {
        let reply = self.post_json("/v1/release", &lane_lease_request(card, lease, owner)?)?;
        if reply["key"] == card && reply["epoch"] == lease.epoch && reply["released"] == true {
            Ok(())
        } else {
            Err(KeeperError::Decode(
                "Keeper did not acknowledge the lane release".into(),
            ))
        }
    }
}

/// Validate the public generation and include the private owner proof in a mutation request.
fn lane_lease_request(
    card: &str,
    lease: &LaneLease,
    owner: &LaneOwner<'_>,
) -> Result<serde_json::Value, KeeperError> {
    if lease.holder.lane != owner.lane
        || lease.holder.host != owner.host
        || lease.epoch == 0
        || owner.owner_token.trim().is_empty()
    {
        return Err(KeeperError::Decode(
            "lane lease does not identify the caller".into(),
        ));
    }
    Ok(serde_json::json!({"key":card, "epoch":lease.epoch, "lane_owner":owner}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keeper::tests::{claim, serve_once};
    use serde_json::{Value, json};

    #[test]
    fn two_lane_clients_receive_distinct_acquired_and_held_replies() {
        let claim = claim();
        let holder = LaneHolder {
            lane: "lane/fixture-a".into(),
            host: "fixture-a".into(),
            lease_until: "2030-01-01T00:00:00Z".into(),
        };
        let lease = LaneLease {
            epoch: 4,
            holder: holder.clone(),
        };
        let mut body = serde_json::to_value(&claim).unwrap();
        body["lease"] = json!(lease);
        let (winner_url, winner_server) = serve_once(200, "OK", &body.to_string());
        let (loser_url, loser_server) = serve_once(
            409,
            "Conflict",
            &json!({"error":"lease_held","holder":holder}).to_string(),
        );
        let owner = LaneOwner {
            lane: &holder.lane,
            host: &holder.host,
            owner_token: "fixture-owner-proof",
        };
        let competitor = LaneOwner {
            lane: "lane/fixture-b",
            host: "fixture-b",
            owner_token: "fixture-competitor-proof",
        };
        std::thread::scope(|scope| {
            let winner = scope.spawn(|| {
                HttpKeeper::new(&winner_url)
                    .claim_lane("a", &claim.card, &owner)
                    .unwrap()
            });
            let loser = scope.spawn(|| {
                HttpKeeper::new(&loser_url)
                    .claim_lane("b", &claim.card, &competitor)
                    .unwrap()
            });
            let LaneClaim::Taken {
                claim: acquired,
                lease: acquired_lease,
            } = winner.join().unwrap()
            else {
                panic!("missing acquired lease")
            };
            assert_eq!(*acquired, claim);
            assert_eq!(acquired_lease, lease);
            let LaneClaim::Held(actual_holder) = loser.join().unwrap() else {
                panic!("missing public holder")
            };
            assert_eq!(actual_holder, holder);
        });
        for (server, expected) in [(winner_server, owner), (loser_server, competitor)] {
            let request: Value = serde_json::from_str(&server.join().unwrap().body).unwrap();
            assert_eq!(request["card"], claim.card);
            assert_eq!(request["lane_owner"], json!(expected));
        }
    }

    #[test]
    fn lane_mutations_send_the_lease_generation_and_owner_proof() {
        let owner = LaneOwner {
            lane: "lane/fixture",
            host: "fixture",
            owner_token: "fixture-owner-proof",
        };
        let mut lease = LaneLease {
            epoch: 9,
            holder: LaneHolder {
                lane: owner.lane.into(),
                host: owner.host.into(),
                lease_until: "2030-01-01T00:00:00Z".into(),
            },
        };
        let original = lease.clone();
        lease.holder.lease_until = "2030-01-01T00:01:00Z".into();
        let (url, heartbeat) = serve_once(200, "OK", &json!(lease).to_string());
        assert_eq!(
            HttpKeeper::new(&url)
                .renew_lane("demo:ITEM", &original, &owner)
                .unwrap(),
            lease
        );
        let (url, release) = serve_once(
            200,
            "OK",
            &json!({"key":"demo:ITEM","epoch":9,"released":true}).to_string(),
        );
        HttpKeeper::new(&url)
            .release_lane("demo:ITEM", &lease, &owner)
            .unwrap();
        for server in [heartbeat, release] {
            let request: Value = serde_json::from_str(&server.join().unwrap().body).unwrap();
            assert_eq!(
                request,
                json!({"key":"demo:ITEM","epoch":9,"lane_owner":owner})
            );
        }
        let other = LaneOwner {
            lane: "lane/other",
            ..owner
        };
        assert!(lane_lease_request("demo:ITEM", &lease, &other).is_err());
    }
}
