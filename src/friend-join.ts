export interface FriendMatchEndpoint {
  address: string;
  port: number;
  password_required: boolean;
}

export async function connectFriendMatch(
  match: FriendMatchEndpoint,
  prompt: (connect: (password: string) => void) => void,
  connect: (server: string, password: string) => Promise<void>,
  isCurrent: () => boolean,
): Promise<void> {
  if (!isCurrent()) return;
  const server = `${match.address}:${match.port}`;
  if (match.password_required) {
    prompt((password) => {
      if (isCurrent()) void connect(server, password);
    });
  } else {
    await connect(server, "");
  }
}
