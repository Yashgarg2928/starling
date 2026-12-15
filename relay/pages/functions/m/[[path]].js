// Everything under /m/<mesh>/ goes to that mesh's Durable Object in the relay worker.
export async function onRequest({ request, env }) {
  const m = new URL(request.url).pathname.match(/^\/m\/([0-9a-f]{32})(\/|$)/);
  if (!m) return new Response("Not found", { status: 404 });
  return env.MESH.get(env.MESH.idFromName(m[1])).fetch(request);
}
