const menu = document.querySelector('.toggle');
const navigation = document.querySelector('#navigation');

function setMenu(open) {
  menu.setAttribute('aria-expanded', String(open));
  navigation.classList.toggle('show', open);
}

menu.hidden = false;
menu.parentElement.classList.add('toggle-ready');
menu.addEventListener('click', event => {
  setMenu(!navigation.classList.contains('show'));
  if (event.detail === 0 && navigation.classList.contains('show')) navigation.querySelector('a').focus();
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && navigation.classList.contains('show')) {
    setMenu(false);
    menu.focus();
  }
});

const choices = document.querySelector('.switch');
if (choices) {
  const buttons = choices.querySelectorAll('button');
  function choose(active) {
    for (const button of buttons) {
      button.setAttribute('aria-pressed', String(button === active));
      document.getElementById(button.getAttribute('aria-controls')).hidden = button !== active;
    }
  }
  for (const button of buttons) button.addEventListener('click', () => choose(button));
  choose(buttons[0]);
  choices.hidden = false;
}

// Keep the window inside the illustration, including after an orientation change.
const pane = document.querySelector('.pane');
if (pane) {
  const stage = pane.parentElement;
  const handle = pane.querySelector('.pane-bar');
  const zoom = pane.querySelector('.zoom');
  const clamp = (n, max) => Math.max(0, Math.min(n, max));
  let drag;

  function move(left, top) {
    pane.style.left = clamp(left, stage.clientWidth - pane.offsetWidth) + 'px';
    pane.style.top = clamp(top, stage.clientHeight - pane.offsetHeight) + 'px';
  }

  function resetPosition() {
    pane.style.left = '';
    pane.style.top = '';
    drag = undefined;
    delete pane.dataset.moving;
  }

  function resize(large) {
    resetPosition();
    pane.classList.toggle('is-large', large);
    pane.toggleAttribute('data-drag', !large);
    zoom.setAttribute('aria-pressed', String(large));
    zoom.setAttribute('aria-label', large ? '还原示意窗口' : '放大示意窗口');
  }

  resize(false);
  zoom.hidden = false;
  zoom.addEventListener('click', () => resize(!pane.classList.contains('is-large')));
  handle.addEventListener('pointerdown', event => {
    if (event.button !== 0 || !event.isPrimary || zoom.contains(event.target) || !pane.hasAttribute('data-drag')) return;
    handle.setPointerCapture(event.pointerId);
    drag = { x: event.clientX - pane.offsetLeft, y: event.clientY - pane.offsetTop };
    pane.dataset.moving = '';
  });
  handle.addEventListener('pointermove', event => {
    if (drag && handle.hasPointerCapture(event.pointerId)) move(event.clientX - drag.x, event.clientY - drag.y);
  });
  handle.addEventListener('lostpointercapture', () => {
    drag = undefined;
    delete pane.dataset.moving;
  });
  pane.addEventListener('keydown', event => {
    const directions = { ArrowLeft: [-1,0], ArrowUp: [0,-1], ArrowRight: [1,0], ArrowDown: [0,1] };
    if (event.key === 'Escape') resize(false);
    if (!Object.hasOwn(directions, event.key) || !pane.hasAttribute('data-drag')) return;
    event.preventDefault();
    const [x, y] = directions[event.key];
    move(pane.offsetLeft + x * 12, pane.offsetTop + y * 12);
  });
  new ResizeObserver(resetPosition).observe(stage);
}
