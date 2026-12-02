export async function stopDecryptingIfActive(js, press) {
  const hasStop = await js(`Array.from(document.querySelectorAll('section[aria-label="Accounts"] form')).some((form) =>
    form.querySelector('input[type="hidden"][name="$action"][value="stop-decrypting"]') && form.querySelector("button"))`);
  // The press helper waits for the button to become enabled.
  if (hasStop) await press("Stop decrypting");
}
