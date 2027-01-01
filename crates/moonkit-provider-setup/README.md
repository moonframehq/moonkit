# moonkit-provider-setup

Shared provider catalog, configuration, sign-in and model checks extracted from
[Moltis](https://github.com/moltis-org/moltis/tree/81e2eba28661a55541b0d40347fa0e8a05a15a70/crates).
See [LICENSE.md](LICENSE.md) for the upstream notice.

The default build has no async runtime. It exposes Moltis preset and alias
lookup, offer order, endpoint normalization, custom IDs, saved configuration
import, scoped credential resolution, model visibility and local setup rules.
Catalog membership describes a configuration that can be read. The host
decides whether its build and profile can run that provider.

## Connecting a provider

Enable the `network` feature for OAuth, discovery and probes on the host's
Tokio runtime. Run credential store operations off the UI thread.

1. Validate the draft with `normalize_base_url` and apply the execution host's
   network policy. Use a separate stable instance ID per account. Reauthorize
   when the provider kind or destination changes. The host supplies an
   authorized `CredentialHost` view. No code reads keys from the environment,
   the home directory or other profiles by default.
2. For OAuth, use `OAuthClient::login` and send the prompt only to the private
   sign-in UI. Codex uses loopback PKCE. For manual paste-back, keep a
   `BrowserLogin` from `begin_browser` and consume it with `finish`. Copilot
   exchanges the GitHub device grant for an API token. Supply the same stable
   device ID to Kimi login and inference. Codex CLI import accepts only data
   supplied by the host after explicit consent.
3. Persist `OAuthTokens::encode_secret` only in the credential store. Bind each
   secret to its profile, instance, provider and approved destination. Validate
   the registration with `check_binding` and use only the matching preset API
   root or an approved Copilot API host. Serialize reload, `refresh_if_needed`
   and atomic replacement under the host's per-account lock. On sign-out,
   invalidate the account revision, cancel pending work and delete the secret.
4. Build a `moonkit_providers::Endpoint` with the approved destination, preset,
   credentials and protocol. Call `discover_models` for advertised choices
   and `model_candidates` for offline display. Both include preferred models.
   A cached or advertised model remains untested until it answers.
5. Obtain explicit consent before potentially billable tests. Share a
   `ProbeRunner` within the profile to enforce concurrency and cooldowns.
   Keep progress provisional. Apply the final outcomes only if the revision,
   account and destination still match and the operation was not cancelled.
   Use `DisabledModelsStore` with namespaced IDs. Re-testing support leaves
   user-disabled choices intact.

## Local models

The default `local` module reads current and legacy Moltis configuration,
validates GGUF and MLX sources, and supplies memory tiers and idle deadlines.
Enable `local-models` for the following operations on the host's Tokio runtime.

1. Provide a `LocalModelHost` backed by the profile's inference service. Its
   `hardware` reports RAM and usable backends. A host that needs Apple Silicon,
   an MLX installation or a GPU must verify those requirements itself. Use
   `Hardware::suggested` and `LocalModelEntry::registered` for catalog models.
   `search_hf` finds custom sources for `custom_gguf` and `custom_mlx`.
2. Open one `ModelCache` per private, existing, absolute cache directory.
   Keep the directory under exclusive host control. Imported file paths must
   be inside it. Use `HuggingFace::new` with a dedicated credential-free
   client builder for public models. A host with additional access policies
   or a private mirror supplies its own `HubTransport`.
3. Obtain download consent. `ensure_cached` stages files, streams progress and
   publishes validated downloads by rename. It checks available sizes, GGUF
   magic, MLX configuration presence and the shards listed in the index.
   Existing invalid files cause an error. These checks cannot establish
   authenticity or prove the model can run. Load only trusted data with
   remote code disabled. The host controls disk quotas and repairs.
4. Create a `ModelLifecycleManager` per profile and persist `config()` after
   successful changes. `load_model` uses the cache, then calls the host with
   a path and cancellation token. The host provides live activity and memory
   usage and must release models atomically with checking for active inference.
   `remove_model` unregisters a model and retains cached files.
5. After activity or configuration changes, use `next_idle_deadline` to arm
   a one-shot timer. Pass Unix seconds to `check_idle_models` at expiry.
   A per-model timeout of zero disables eviction. No timer runs in Moonkit.
