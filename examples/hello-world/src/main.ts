const app = document.getElementById("app")!;

app.innerHTML = `
  <div style="display: flex; flex-direction: column; align-items: center; justify-content: center; height: 100vh; gap: 1rem;">
    <h1 style="font-size: 3rem;">⚡ Tauron</h1>
    <p style="color: #666;">Edit <code>src/main.ts</code> and save to see hot reload</p>
    <button id="counter" style="padding: 0.5rem 1rem; font-size: 1rem; cursor: pointer;">
      Count: 0
    </button>
  </div>
`;

let count = 0;
const button = document.getElementById("counter")!;
button.addEventListener("click", () => {
  count++;
  button.textContent = `Count: ${count}`;
});
