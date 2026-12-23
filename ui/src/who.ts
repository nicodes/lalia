/** "a", "a and b", "a, b and 3 more". A list can give fewer names than `count`. */
export const who = (names: string[], count = names.length) => {
  const parts = count > names.length ? [...names, `${count - names.length} more`] : names;
  return parts.length < 2 ? parts.join("") : `${parts.slice(0, -1).join(", ")} and ${parts.at(-1)}`;
};
