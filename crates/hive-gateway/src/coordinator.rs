//! The coordinator's own instructions, and the update of those that came with the first Hive.
use crate::{Result, config::App};
use hivedb_core::PutOptions;
use serde_json::json;
use sha2::{Digest, Sha256};

pub(crate) const PROMPT: &str = include_str!("coordinator.md");

/// SHA-256 of every coordinator prompt that Hive has shipped (trimmed). They order it to delegate first and name
/// tools that are not here. When `PROMPT` changes, add the one before.
const SHIPPED: [&str; 20] = [
    "6cdf3af695b65a1f1bb17dc0e14c820c9c0ace5236b55cd5d8f74ed1b5fefc5f",
    "4043e1669fa7e74d8e97f3240a4681e63f222b31522a024d0556330d972aee65",
    "c3bd31279fba69d7c8b652fb735adbcc4bbeac2770e74418c0f75f9978612005",
    "59cedfc04b07cf78ec5adef7fd817532056b3ed4ec8c8e85ca8440e7f708829a",
    "94d07204c515ce0902098ffc1bfa3ae978dceaa0b6b0f1a9e6c30d43a4d1cb22",
    "4c52b164e79ca3f47545d4432886764192d1ff1ea7bf9719c9c0c1a1f6bb5765",
    "33f475ced513fffffccc11949a767d287385f97172ffc0b14547322add1e8044",
    "aa7803947f47e0b8a6015b6c02ec88aa40a7bfae5a6561c3880d952043b64867",
    "f61121ed0b6c9504caef1ac6aa5d34e7ef7b2e509f761ccfda90dbc7ef3c1fc5",
    "dcc699a1453ca139cbd19d246e512a4e691647746763f5af83a73c4be63ba473",
    "783bde3ec268b19eafc86ee1250fa6c0104247a6a6412400bb05f15035883310",
    "2c6a22caa905dbe83259b7f7c5a2174f41c378accd9b43a9a73b69bec9afd377",
    "1a91b603f0f3ca5363a15066ab6d6284ed42ad68b0fe6c5227c8b6c647ec0d44",
    "d0e4e085d030b5d6026672942f227f901d173230ffdc03c2d4618e98c0128a6f",
    "ddcabf3066cd4a2e348f6c69e0187c50a0914bc91efec261460a232459fe882e",
    "77150778fb315c2b90b0574be0e8561c83c07e294ebcdb828582fff67527495a",
    "267a8dada446f0e57e139848ab9e5a154a3133f9b3968fd19c0dc0e14c6b4442",
    "21049da27364fc114afbb5748b8b8bd2765afdda2bd741efdaf447113f89a0c1",
    "2332c59e782d24a82f69f44358ff73247589bd7f7166a27063d5ef5e11c6d168",
    "fb1ee1a90fc6b8a317521837935462e11445a1d84c9eefe8e8041e536e8de033",
];

/// Whether nobody wrote this prompt: it is empty or one that Hive shipped.
fn shipped(prompt: &str) -> bool {
    let prompt = prompt.trim();
    prompt.is_empty() || SHIPPED.contains(&hex::encode(Sha256::digest(prompt.as_bytes())).as_str())
}

/// Gives the current instructions to the coordinators that have shipped ones, and keeps the previous ones in
/// `system_prompt_previous`. A prompt that the person wrote or edited is never touched.
pub(crate) fn update_prompts(app: &App) -> Result<()> {
    for row in app.db.col_scan("agents", &Default::default())? {
        let mut agent = row.doc;
        let before = agent["system_prompt"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if agent["role"] != "coordinator" || !shipped(&before) {
            continue;
        }
        agent["system_prompt"] = json!(PROMPT.trim());
        if !before.trim().is_empty() {
            agent["system_prompt_previous"] = json!(before);
        }
        app.db.col_put(
            "agents",
            &row.id,
            &agent,
            PutOptions {
                expected_version: Some(row.version),
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_prompt_that_nobody_wrote_is_replaced() {
        assert!(shipped(" \n"));
        assert!(!shipped("Eres mi asistente"));
        assert!(!shipped(PROMPT), "the current one stays");
    }
}
