/** `lalia #12` for the usual addresses, otherwise the address itself. */
export function short(address: string) {
  const [, , , repo, number] = parts(address);
  return repo ? `${repo} #${number}` : address.replace(/^https?:\/\//, "");
}

const parts = (address: string) => /^https?:\/\/([^/]+\/)((?:.+\/)?)([^/]*[^/-][^/]*)\/(?:-\/)?(?:pull|pulls|merge_requests|pull-requests)\/(\d+)\b/.exec(address) ?? [];

/** The short form of each address, with the owner, and then the host, only where two would look the same. */
export function shorts(addresses: string[]) {
  const forms = addresses.map((address) => {
    const [, host, owner, repo, number] = parts(address);
    return repo ? [short(address), `${owner}${repo} #${number}`, `${host}${owner}${repo} #${number}`] : [short(address)];
  });
  const twins = (at: number, form: string) => forms.filter((f) => (f[at] ?? f.at(-1)) === form).length > 1;
  return forms.map((f) => f.find((form, at) => !twins(at, form)) ?? f.at(-1)!);
}
