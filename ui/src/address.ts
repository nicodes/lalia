/** `lalia #12` for the usual addresses, otherwise the address itself. */
export function short(address: string) {
  const [, repo, number] = /^https?:\/\/[^/]+\/(?:.+\/)?([^/]*[^/-][^/]*)\/(?:-\/)?(?:pull|pulls|merge_requests|pull-requests)\/(\d+)\b/.exec(address) ?? [];
  return repo ? `${repo} #${number}` : address.replace(/^https?:\/\//, "");
}
