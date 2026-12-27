from importlib.metadata import version

import t3client_rs
from t3client_rs import tools


def test_the_public_names_exist() -> None:
    assert t3client_rs.__version__ == version("t3client-rs")
    for name in t3client_rs.__all__:
        assert hasattr(t3client_rs, name)


def test_the_tools_are_listed_once() -> None:
    names = [tool.name for tool in tools.ALL_TOOLS]
    assert len(names) == len(set(names)) == 69
    assert not tools.THREAD_LAUNCH.read_only
    assert tools.THREAD_LIST.read_only
    assert repr(tools.THREAD_LIST) == "ToolSpec(name='t3_thread_list', read_only=True)"
