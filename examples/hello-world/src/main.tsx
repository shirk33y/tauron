function App() {
  return (
    <div style={{
      display: "flex",
      flexDirection: "column",
      alignItems: "center",
      justifyContent: "center",
      height: "100vh",
      gap: "1rem",
      fontFamily: "system-ui, sans-serif",
    }}>
      <h1 style={{ fontSize: "3rem" }}>⚡ Tauron</h1>
      <p style={{ color: "#666" }}>Edit <code>src/main.tsx</code> and save to reload</p>
      <Counter />
    </div>
  );
}

function Counter() {
  let count = 0;
  const btn = (
    <button
      style={{ padding: "0.5rem 1rem", fontSize: "1rem", cursor: "pointer" }}
      onClick={() => {
        count++;
        btn.textContent = `Count: ${count}`;
      }}
    >
      Count: 0
    </button>
  ) as HTMLButtonElement;

  return btn;
}

const app = document.getElementById("app")!;
app.replaceChildren(App());
