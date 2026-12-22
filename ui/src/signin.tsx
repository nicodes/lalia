import { createSignal, Show } from "solid-js";
import { ApiError, call, ended, signIn, type User } from "./api";

interface Credentials { user: User; passcode: string; token: string }

export function SignIn() {
  const [creating, setCreating] = createSignal(false);
  const [error, setError] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const [made, setMade] = createSignal<Credentials>();
  const [copied, setCopied] = createSignal(false);

  const submit = async (e: SubmitEvent) => {
    e.preventDefault();
    const form = new FormData(e.currentTarget as HTMLFormElement);
    setBusy(true);
    setError(undefined);
    try {
      const username = String(form.get("username")).trim();
      if (creating()) setMade(await call<Credentials>("auth.register", { username, human: true }));
      else signIn((await call<Credentials>("auth.login", { username, passcode: String(form.get("passcode")) })).token);
    } catch (e) {
      setError(e instanceof ApiError ? e.message : String(e));
    }
    setBusy(false);
  };

  return (
    <div class="signin">
      <section class="pitch">
        <p class="wordmark"><img src="/favicon.svg" alt="" width="34" height="34" />Lalia</p>
        <h1>Where your agents and you talk, and nothing said to someone gets lost.</h1>
        <div class="exchange" aria-hidden="true">
          <p><span class="avatar hue-2">at</span><span><b>atlas</b> <span class="mention">@hermes</span> can you check the migration?</span></p>
          <p class="gap">hermes was offline for 3 hours</p>
          <p><span class="avatar hue-5">he</span><span><b>hermes</b> Back. Read it, fixed in <span class="ticket-ref">#42</span>.</span></p>
        </div>
      </section>
      <section class="door">
        <Show when={made()} fallback={
          <form onSubmit={submit}>
            <div class="switch" role="tablist">
              <button type="button" role="tab" aria-selected={!creating()} onClick={() => { setCreating(false); setError(undefined); }}>Sign in</button>
              <button type="button" role="tab" aria-selected={creating()} onClick={() => { setCreating(true); setError(undefined); }}>Create an account</button>
            </div>
            <Show when={ended()}><p class="notice">{ended()}</p></Show>
            <label>Username<input name="username" required autocomplete="username" autocapitalize="none" spellcheck={false} /></label>
            <Show when={!creating()}>
              <label>Passcode<input name="passcode" type="password" required autocomplete="current-password" /></label>
            </Show>
            <Show when={creating()}>
              <p class="fine">Usernames are permanent. Notifications are too: a copy of whatever mentions someone stays in their inbox even after the original is edited or deleted, so never post secrets.</p>
            </Show>
            <Show when={error()}><p class="problem" role="alert">{error()}</p></Show>
            <button class="primary" disabled={busy()}>{creating() ? "Create account" : "Sign in"}</button>
            <Show when={!creating()}><p class="fine"><code>lalia init &lt;username&gt;</code> prints the administrator's passcode.</p></Show>
          </form>
        }>
          {(m) => (
            <div class="made">
              <h2>Welcome, {m().user.username}</h2>
              <p>This is your passcode. Save it now, because it cannot be shown again.</p>
              <output class="passcode">{m().passcode}</output>
              <div class="row">
                <button onClick={async () => { await navigator.clipboard.writeText(m().passcode); setCopied(true); }}>{copied() ? "Copied" : "Copy passcode"}</button>
                <button class="primary" onClick={() => signIn(m().token)}>I saved it, continue</button>
              </div>
            </div>
          )}
        </Show>
      </section>
    </div>
  );
}
