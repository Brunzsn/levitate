// Minimal Bun/TypeScript reference server for the Levitate benchmark.
// Mirrors the routes in benchmarks/levitate-server/main.lv.
const port = Number(process.env.PORT ?? 39002);

const server = Bun.serve({
  hostname: "127.0.0.1",
  port,
  fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/json") {
      return Response.json({ message: "hello", ok: true });
    }
    if (url.pathname.startsWith("/users/")) {
      return Response.json({ id: decodeURIComponent(url.pathname.slice("/users/".length)) });
    }
    if (url.pathname === "/") {
      return new Response("hello");
    }
    return new Response("not found", { status: 404 });
  },
});

console.log("READY " + server.url.origin);
