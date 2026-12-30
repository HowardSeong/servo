globalThis.pageBoots = (globalThis.pageBoots || 0) + 1;
const button = document.createElement("div");
button.id = "counter";
document.body.appendChild(button);
if (document.getElementById("counter") !== button) throw Error("identity");
document.body.removeChild(button);
if (document.getElementById("counter") !== null) throw Error("detach");
try {
    document.body.removeChild(button);
    throw Error("missing exception");
} catch (error) {
    if (error.name !== "NotFoundError") throw error;
}
document.body.appendChild(button);
let clicks = 0;
button.addEventListener("click", event => {
    if (event.eventPhase !== 2 || event.target !== button || event.currentTarget !== button ||
        document.getElementById("counter") !== button) throw Error("target");
    if (!event.isTrusted) {
        event.preventDefault();
        if (!event.defaultPrevented) throw Error("cancel");
        return;
    }
    button.textContent = "클릭 " + (++clicks) + " / " + button.offsetHeight;
    if (clicks % 2 === 1) event.preventDefault();
});
button.textContent = "준비 " + pageBoots;
